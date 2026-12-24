//! Approved edits against a live workspace (specification Section 6.5).
//!
//! The oracle is the real export: after each edit it must show the
//! `written_hash` of the result at the place of the target, and every other
//! record, every other byte, and every other row unchanged.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use adapter_generic::GenericAdapter;
use alf_core::{
    content_hash, Adapter, AlfReader, Edit, Layer, MemoryRecord, MemoryType, Operation, Outcome,
};
use pretty_assertions::assert_eq;
use rusqlite::types::Value;
use rusqlite::Connection;
use serde_json::json;
use tempfile::TempDir;
use uuid::Uuid;
use walkdir::WalkDir;

const AGENT: Uuid = Uuid::from_u128(0xA5);
const DB: &str = "data/brain.db";

/// The export reads the vault of the agent below the home folder.
fn isolate_home() {
    static HOME: OnceLock<TempDir> = OnceLock::new();
    HOME.get_or_init(|| {
        let home = TempDir::new().unwrap();
        std::env::set_var("ALF_HOME", home.path());
        std::env::set_var("HOME", home.path());
        home
    });
}

fn source(id: &str, glob: &str, chunking: &str, more: serde_json::Value) -> serde_json::Value {
    let mut source = json!({
        "id": id, "glob": glob, "chunking": chunking,
        "memory_type": "semantic", "namespace": "curated",
    });
    source
        .as_object_mut()
        .unwrap()
        .extend(more.as_object().unwrap().clone());
    source
}

fn rows_source(more: serde_json::Value) -> serde_json::Value {
    source(
        "brain",
        DB,
        "sqlite_rows",
        json!({"create_target": true, "sqlite": merge(
            json!({"table": "memories", "id_column": "id", "content_column": "content"}),
            more,
        )}),
    )
}

fn merge(mut a: serde_json::Value, b: serde_json::Value) -> serde_json::Value {
    let more = b.as_object().unwrap().clone();
    a.as_object_mut().unwrap().extend(more);
    a
}

struct Workspace {
    _tmp: TempDir,
    path: PathBuf,
}

/// What an export shows.
#[derive(Debug)]
struct Exported {
    /// In file order, then in row or line order.
    records: Vec<MemoryRecord>,
    identity: Option<String>,
}

impl Exported {
    /// The content hash of each record, by its ID.
    fn hashes(&self) -> BTreeMap<String, String> {
        self.records
            .iter()
            .map(|r| (r.id.to_string(), content_hash(&r.content)))
            .collect()
    }

    /// The same, with the file in place of the ID: a write can change the ID of
    /// a Markdown record.
    fn file_hashes(&self) -> Vec<(String, String)> {
        let mut hashes: Vec<_> = self
            .records
            .iter()
            .map(|r| {
                let file = r.source.origin_file.clone().unwrap();
                (file, content_hash(&r.content))
            })
            .collect();
        hashes.sort();
        hashes
    }

    fn with(&self, content: &str) -> &MemoryRecord {
        self.records.iter().find(|r| r.content == content).unwrap()
    }
}

/// Every table and its rows.
type Rows = BTreeMap<String, Vec<Vec<Value>>>;

impl Workspace {
    fn new(sources: Vec<serde_json::Value>, files: &[(&str, &str)]) -> Self {
        Self::with_map(
            json!({"version": 1, "identity_file": "IDENTITY.md", "memory_sources": sources}),
            files,
        )
    }

    fn with_map(map: serde_json::Value, files: &[(&str, &str)]) -> Self {
        isolate_home();
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("workspace");
        fs::create_dir(&path).unwrap();
        let ws = Self { _tmp: tmp, path };
        ws.write(".alf-map.json", &map.to_string());
        for (name, text) in files {
            ws.write(name, text);
        }
        ws
    }

    /// A workspace with one database.
    fn rows(more: serde_json::Value, sql: &str) -> Self {
        let ws = Self::new(vec![rows_source(more)], &[]);
        fs::create_dir(ws.path.join("data")).unwrap();
        ws.db().execute_batch(sql).unwrap();
        ws
    }

    fn db(&self) -> Connection {
        let db = Connection::open(self.path.join(DB)).unwrap();
        db.busy_timeout(Duration::ZERO).unwrap();
        db
    }

    fn write(&self, name: &str, text: &str) {
        let file = self.path.join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }

    fn text(&self, name: &str) -> String {
        fs::read_to_string(self.path.join(name)).unwrap()
    }

    fn export(&self) -> Exported {
        let out = TempDir::new().unwrap();
        let archive = out.path().join("out.alf");
        let binding = &GenericAdapter.discover_agents(&self.path).unwrap()[0];
        GenericAdapter
            .export_agent(binding, AGENT, &archive)
            .unwrap();
        let mut reader = AlfReader::new(fs::File::open(&archive).unwrap()).unwrap();
        let mut records = reader.read_all_memory().unwrap();
        records.sort_by_key(|r| {
            let raw = r.raw_source_format.as_ref().unwrap();
            let line = raw.get("line_start").and_then(|l| l.as_u64());
            let row = raw.get("sqlite_id").map(|id| id.to_string());
            (r.source.origin_file.clone(), line, row)
        });
        let identity = reader.read_identity().unwrap();
        Exported {
            records,
            identity: identity.and_then(|i| i.prose?.identity_profile),
        }
    }

    /// Every file and its bytes, without the agent ID file of the export and
    /// without databases.
    fn bytes(&self) -> BTreeMap<String, Vec<u8>> {
        WalkDir::new(&self.path)
            .into_iter()
            .map(Result::unwrap)
            .filter(|e| e.path().is_file() && e.file_name() != ".alf-agent-id")
            .filter(|e| !e.path().to_string_lossy().contains(".db"))
            .map(|e| {
                let name = e.path().strip_prefix(&self.path).unwrap();
                let name = name.to_str().unwrap().to_string();
                (name, fs::read(e.path()).unwrap())
            })
            .collect()
    }

    /// Every row of the database, also of the tables that the map does not name.
    fn all_rows(&self) -> Rows {
        if !self.path.join(DB).is_file() {
            return Rows::new();
        }
        let db = self.db();
        let tables: Vec<String> = db
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        tables
            .into_iter()
            .map(|table| {
                let quoted = table.replace('"', "\"\"");
                let mut statement = db.prepare(&format!("SELECT * FROM \"{quoted}\"")).unwrap();
                let columns = statement.column_count();
                let rows = statement
                    .query_map([], |row| (0..columns).map(|i| row.get(i)).collect())
                    .unwrap()
                    .map(Result::unwrap)
                    .collect();
                (table, rows)
            })
            .collect()
    }

    fn apply(&self, edits: &[Edit]) -> Vec<Outcome> {
        let binding = &GenericAdapter.discover_agents(&self.path).unwrap()[0];
        let results = GenericAdapter.apply_edits(binding, AGENT, edits).unwrap();
        assert_eq!(
            results.iter().map(|r| r.edit_id).collect::<Vec<_>>(),
            edits.iter().map(|e| e.id).collect::<Vec<_>>()
        );
        results.into_iter().map(|r| r.outcome).collect()
    }

    /// Apply one edit that must write `file` and nothing else.
    fn apply_one(&self, edit: Edit, file: &str) -> String {
        let before = self.export();
        let mut bytes = self.bytes();
        let outcome = self.apply(std::slice::from_ref(&edit)).remove(0);
        let Outcome::Applied {
            target_key,
            written_hash,
            wrote,
        } = outcome
        else {
            panic!("not applied: {outcome:?}");
        };
        assert_eq!(wrote[0], self.path.join(file));

        // Only this file changed, and no temporary file is left.
        let mut after_bytes = self.bytes();
        let database = file.ends_with(".db");
        if !database {
            assert_eq!(wrote.len(), 1);
            assert_ne!(bytes.remove(file), after_bytes.remove(file));
        }
        assert_eq!(bytes, after_bytes);

        // The export shows exactly the written hash at the target.
        let after = self.export();
        if edit.layer == Layer::Identity {
            assert_eq!(before.hashes(), after.hashes());
            assert_eq!(after.identity.as_deref().map(content_hash), written_hash);
            return target_key;
        }
        assert_eq!(before.identity, after.identity);
        let mut expected = before.file_hashes();
        if edit.operation != Operation::Create {
            let old = (file.to_string(), before.hashes()[&target_key].clone());
            expected.remove(expected.iter().position(|e| *e == old).unwrap());
        }
        match &written_hash {
            Some(hash) => expected.push((file.to_string(), hash.clone())),
            None => assert_eq!(edit.operation, Operation::Delete),
        }
        expected.sort();
        assert_eq!(after.file_hashes(), expected);
        if edit.operation == Operation::Create || database {
            assert_eq!(after.hashes().get(&target_key), written_hash.as_ref());
        }

        // After a crash before the report, the same create comes again.
        if edit.operation == Operation::Create {
            let again = self.apply(&[edit]).remove(0);
            assert_eq!(
                again,
                Outcome::AlreadyApplied {
                    target_key: target_key.clone(),
                    written_hash,
                }
            );
            assert_eq!(self.export().hashes(), after.hashes());
        }
        target_key
    }

    /// Apply one edit that must write nothing.
    fn refuse(&self, edit: Edit) -> Outcome {
        let before = (self.bytes(), self.all_rows());
        let outcome = self.apply(&[edit]).remove(0);
        assert_eq!((self.bytes(), self.all_rows()), before);
        outcome
    }

    fn refuse_reason(&self, edit: Edit) -> String {
        match self.refuse(edit) {
            Outcome::Failed { reason } => reason,
            other => panic!("not failed: {other:?}"),
        }
    }

    #[track_caller]
    fn refuses(&self, edit: Edit, part: &str) {
        let reason = self.refuse_reason(edit);
        assert!(reason.contains(part), "{reason}");
    }
}

fn edit(layer: Layer, operation: Operation, key: Option<&str>, content: Option<&str>) -> Edit {
    Edit {
        id: Uuid::now_v7(),
        layer,
        operation,
        target_key: key.map(str::to_string),
        content: content.map(str::to_string),
        content_hash: content.map(content_hash),
        base_hash: None,
        note_for: None,
    }
}

fn update(record: &MemoryRecord, content: &str) -> Edit {
    let key = record.id.to_string();
    Edit {
        base_hash: Some(content_hash(&record.content)),
        ..edit(Layer::Memory, Operation::Update, Some(&key), Some(content))
    }
}

fn delete(record: &MemoryRecord) -> Edit {
    let key = record.id.to_string();
    Edit {
        base_hash: Some(content_hash(&record.content)),
        ..edit(Layer::Memory, Operation::Delete, Some(&key), None)
    }
}

fn create(content: &str) -> Edit {
    edit(Layer::Memory, Operation::Create, None, Some(content))
}

fn update_identity(key: &str, base: &str, content: &str) -> Edit {
    Edit {
        base_hash: Some(content_hash(base)),
        ..edit(Layer::Identity, Operation::Update, Some(key), Some(content))
    }
}

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

// ---------------------------------------------------------------------------
// Sections and files
// ---------------------------------------------------------------------------

/// A source of each text kind, an episodic source, and an identity file.
fn text_workspace() -> Workspace {
    Workspace::new(
        vec![
            source(
                "journal",
                "journal/*.md",
                "by_heading",
                json!({"memory_type": "episodic", "timestamp": "filename_date"}),
            ),
            source("facts", "facts/*.md", "by_heading", json!({})),
            source("notes", "notes/**/*.md", "per_file", json!({})),
        ],
        &[
            ("IDENTITY.md", "# Bot\nName: Bot\n"),
            ("journal/2026-07-04.md", "## Fixed\nthe pipeline\n"),
            ("facts/a.md", "# Facts\n\n## A\none\n\n\n## B\ntwo"),
            ("facts/b.md", "## A\none\r\n"),
            ("notes/rust.md", "# Rust\n\n## One\n1\n"),
            ("notes/deep/er.md", "deep\n\n"),
            ("other.txt", "no source reads this"),
        ],
    )
}

#[test]
fn sections() {
    let ws = text_workspace();
    ws.apply_one(
        update(ws.export().with("## A\none\n\n"), "## New\nx\ny\n"),
        "facts/a.md",
    );
    assert_eq!(
        ws.text("facts/a.md"),
        "# Facts\n\n## New\nx\ny\n\n\n## B\ntwo"
    );
    ws.apply_one(delete(ws.export().with("## B\ntwo")), "facts/a.md");
    assert_eq!(ws.text("facts/a.md"), "# Facts\n\n## New\nx\ny\n\n\n");
    for bad in ["no heading", "## Only a heading", "## A\n1\n\n## B\n2", " "] {
        ws.refuse_reason(update(ws.export().with("## A\none"), bad));
    }
}

#[test]
fn whole_files() {
    let ws = text_workspace();
    for (file, content) in [
        ("notes/rust.md", "# Rust\n\n## One\n1\n"),
        ("notes/deep/er.md", "deep\n\n"),
    ] {
        // Several headings are fine: the file is one record.
        let new = "# New\n\n## One\n1\n\n## Two\r\n2";
        ws.apply_one(update(ws.export().with(content), new), file);
        assert_eq!(ws.text(file).trim_end(), new);
        let exported = ws.export();
        let record = exported
            .records
            .iter()
            .find(|r| r.source.origin_file.as_deref() == Some(file))
            .unwrap();
        ws.refuses(update(record, " \n"), "the edit has no text");
        ws.apply_one(delete(record), file);
        assert!(!ws.path.join(file).exists());
    }
}

#[test]
fn identity_and_principals() {
    let ws = text_workspace();
    let base = ws.export().identity.unwrap();
    let new = update_identity("identity_profile", &base, "# New\n\n## A\ntext");
    ws.apply_one(new.clone(), "IDENTITY.md");
    assert!(matches!(ws.refuse(new), Outcome::AlreadyApplied { .. }));
    let current_hash = content_hash("# New\n\n## A\ntext");
    assert_eq!(
        ws.refuse(update_identity("identity_profile", &base, "other")),
        Outcome::NeedsReview { current_hash }
    );
    for key in ["soul", "operating_instructions"] {
        ws.refuses(update_identity(key, "", "x"), "maps no file for this block");
    }
    for operation in [Operation::Create, Operation::Delete] {
        ws.refuses(
            edit(Layer::Identity, operation, Some("identity_profile"), None),
            "accepts only an update",
        );
    }
    let user = alf_core::ids::principal_id(AGENT, "human").to_string();
    for operation in [Operation::Create, Operation::Update, Operation::Delete] {
        ws.refuses(
            edit(Layer::Principal, operation, Some(&user), Some("x")),
            "the generic runtime maps no principals",
        );
    }

    fs::remove_file(ws.path.join("IDENTITY.md")).unwrap();
    let gone = update_identity("identity_profile", "", "x");
    ws.refuses(gone.clone(), "does not hold the target");
    let ws = Workspace::with_map(json!({"version": 1, "memory_sources": []}), &[]);
    ws.refuses(gone, "has no identity_file");
}

/// The memory records of the identity file do not change with a memory edit.
#[test]
fn a_file_that_is_identity_and_memory() {
    let sources = |memory_type| {
        vec![source(
            "all",
            "*.md",
            "by_heading",
            json!({"memory_type": memory_type}),
        )]
    };
    let files = [("IDENTITY.md", "## A\none\n")];
    let ws = Workspace::new(sources("semantic"), &files);
    let exported = ws.export();
    ws.refuses(delete(&exported.records[0]), "edit the identity block");
    let base = exported.identity.unwrap();
    let new = update_identity("identity_profile", &base, "## A\ntwo");
    assert!(matches!(
        ws.apply(std::slice::from_ref(&new))[0],
        Outcome::Applied { .. }
    ));
    assert_eq!(ws.text("IDENTITY.md"), "## A\ntwo\n");

    let ws = Workspace::new(sources("episodic"), &files);
    ws.refuses(new, "episodic");
}

#[test]
fn conflict_and_gone_targets() {
    let ws = text_workspace();
    let exported = ws.export();
    for content in ["## A\none\n\n", "deep\n\n"] {
        let record = exported.with(content);
        let current_hash = content_hash(content);
        for mut stale in [update(record, "## A\nnew"), delete(record)] {
            for base in [Some(content_hash("an older text")), None] {
                stale.base_hash = base;
                let review = Outcome::NeedsReview {
                    current_hash: current_hash.clone(),
                };
                assert_eq!(ws.refuse(stale.clone()), review);
            }
        }
        // The store already holds the text, whatever the base is.
        let mut same = update(record, &format!("{}\n", content.trim_end()));
        same.base_hash = None;
        assert_eq!(
            ws.refuse(same),
            Outcome::AlreadyApplied {
                target_key: record.id.to_string(),
                written_hash: Some(current_hash),
            }
        );
    }
    let record = exported.with("deep\n\n");
    fs::remove_file(ws.path.join("notes/deep/er.md")).unwrap();
    ws.refuses(update(record, "new"), "does not hold the target");
    assert_eq!(
        ws.refuse(delete(record)),
        Outcome::AlreadyApplied {
            target_key: record.id.to_string(),
            written_hash: None,
        }
    );
    // A key of one layer is no key of another layer, and a path is no key.
    for key in ["identity_profile", "facts/a.md", "../out.md"] {
        ws.refuses(
            edit(Layer::Memory, Operation::Update, Some(key), Some("x")),
            "does not hold the target",
        );
    }
    let id = exported.records[1].id.to_string();
    ws.refuses(update_identity(&id, "", "x"), "does not hold the target");
}

#[test]
fn episodic_records_are_refused() {
    let ws = text_workspace();
    let exported = ws.export();
    let journal = exported.with("## Fixed\nthe pipeline");
    assert_eq!(journal.memory_type, MemoryType::Episodic);
    ws.refuses(update(journal, "## A\nb"), "episodic");
    ws.refuses(delete(journal), "episodic");

    let mut rows = rows_source(json!({}));
    rows["memory_type"] = json!("episodic");
    let ws = Workspace::new(vec![rows], &[("data/x", "")]);
    ws.db().execute_batch(TABLE).unwrap();
    let exported = ws.export();
    ws.refuses(update(&exported.records[0], "new"), "episodic");
    ws.refuses(delete(&exported.records[0]), "episodic");
    ws.refuses(create("new"), "episodic");
}

/// Edits of several stores in one call name the IDs from before the first write.
#[test]
fn several_edits_in_one_call() {
    let mut rows = rows_source(json!({}));
    rows["create_target"] = json!(false);
    let target = json!({"create_target": true});
    let ws = Workspace::new(
        vec![source("facts", "facts.md", "by_heading", target), rows],
        &[
            ("facts.md", "## A\none\n\n## A\none\n\n## A\none\n"),
            ("data/x", ""),
        ],
    );
    ws.db().execute_batch(TABLE).unwrap();
    let exported = ws.export();
    let r = &exported.records;
    let (rows, sections) = r.split_at(3);
    let outcomes = ws.apply(&[
        update(&sections[0], "## First\n1"),
        delete(&rows[0]),
        update(&rows[1], ""),
        delete(&sections[1]),
        update(&rows[2], "row"),
        delete(&rows[0]),
        update(&sections[2], "## Third\n3"),
        create("a note"),
        create("a note"),
    ]);
    let names: Vec<_> = outcomes
        .iter()
        .map(|outcome| match outcome {
            Outcome::Applied { .. } => "applied",
            Outcome::AlreadyApplied { .. } => "already",
            Outcome::Failed { .. } => "failed",
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        names,
        [
            "applied", "applied", "failed", "applied", "applied", "already", "applied", "applied",
            "already"
        ]
    );
    let text = ws.text("facts.md");
    assert!(
        text.starts_with("## First\n1\n\n## Third\n3\n\n## Note 20"),
        "{text}"
    );
    let after = ws.export();
    assert_eq!(after.records.len(), 5);
    after.with("row");
}

// ---------------------------------------------------------------------------
// New records
// ---------------------------------------------------------------------------

#[test]
fn create_section() {
    let facts = |glob| {
        vec![source(
            "facts",
            glob,
            "by_heading",
            json!({"create_target": true}),
        )]
    };
    let ws = Workspace::new(facts("facts.md"), &[("facts.md", "## A\none")]);
    ws.apply_one(create("## Deploys\nShip on Tuesdays.\n"), "facts.md");
    assert_eq!(
        ws.text("facts.md"),
        "## A\none\n\n## Deploys\nShip on Tuesdays.\n"
    );
    // A text without a heading gets one.
    ws.apply_one(create("Prefers short answers."), "facts.md");
    assert!(ws.text("facts.md").contains("Tuesdays.\n\n## Note 20"));

    let ws = Workspace::new(facts("facts.md"), &[]);
    ws.apply_one(create("## A\none"), "facts.md");
    assert_eq!(ws.text("facts.md"), "## A\none\n");

    // A text that would split becomes one record: its headings go down.
    let ws = Workspace::new(facts("facts.md"), &[]);
    ws.apply_one(create("# T\n\n## A\n1\n\n## B\n2"), "facts.md");
    assert_eq!(ws.text("facts.md"), "## T\n\n### A\n1\n\n### B\n2\n");
    let two = "## A\n1\n```\n## code\n```\n\n## B\n2";
    let lowered = "### A\n1\n```\n## code\n```\n\n### B\n2";
    ws.apply_one(create(two), "facts.md");
    let text = ws.text("facts.md");
    assert!(text.contains("### B\n2\n\n## Note 20"), "{text}");
    assert!(text.ends_with(&format!("\n{lowered}\n")), "{text}");
    // The second run on a later day.
    let stored = format!("## Note 2020-01-31\n{lowered}");
    let ws = Workspace::new(facts("facts.md"), &[("facts.md", &stored)]);
    let target_key = ws.export().with(&stored).id.to_string();
    let written_hash = Some(content_hash(&stored));
    assert_eq!(
        ws.refuse(create(two)),
        Outcome::AlreadyApplied {
            target_key,
            written_hash
        }
    );

    let ws = Workspace::new(facts("facts.md"), &[]);
    fs::write(ws.path.join("facts.md"), b"## A\n\xff\n").unwrap();
    ws.refuses(create("## A\none"), "UTF-8");

    let ws = Workspace::new(facts("facts/new.md"), &[]);
    ws.refuses(create("## A\none"), "folder of facts/new.md does not exist");
    for glob in ["facts/*.md", "**/facts.md", "./facts.md", "../facts.md"] {
        let ws = Workspace::new(facts(glob), &[("facts/a.md", "## A\none\n")]);
        ws.refuses(create("## B\ntwo"), glob);
    }
}

#[test]
fn create_file() {
    let notes = |glob| {
        vec![source(
            "notes",
            glob,
            "per_file",
            json!({"create_target": true}),
        )]
    };
    for (glob, folder, end) in [
        ("notes/*.md", "notes/", ".md"),
        ("notes/**/note-*.txt", "notes/note-", ".txt"),
        ("**/*.md", "", ".md"),
    ] {
        let ws = Workspace::new(notes(glob), &[("notes/a.md", "a")]);
        let edit = create("# New\n\n## One\n1");
        let file = format!("{folder}curated-{}{end}", edit.id);
        ws.apply_one(edit.clone(), &file);
        assert_eq!(ws.text(&file), "# New\n\n## One\n1");

        // The agent changed the new file before the same create comes again.
        ws.write(&file, "changed");
        ws.refuses(edit, "exists already");
    }
    for glob in ["notes/a.md", "*/a-*.md", "notes/**", "notes/*-*.md"] {
        let ws = Workspace::new(notes(glob), &[("notes/a.md", "a")]);
        ws.refuses(create("new"), glob);
    }
    let ws = Workspace::new(notes("notes/*.md"), &[]);
    ws.refuses(create("new"), "does not exist: alf does not make one");
    ws.refuses(create(" "), "the edit has no text");
}

#[test]
fn create_without_a_usable_target() {
    let ws = text_workspace();
    let reason = ws.refuse_reason(create("## A\nnew"));
    assert_eq!(
        reason,
        "no create target in .alf-map.json: set \"create_target\": true on the memory source \
         that takes new records"
    );

    let target = json!({"create_target": true});
    let two = vec![
        source("a", "a.md", "by_heading", target.clone()),
        source("b", "b.md", "by_heading", target.clone()),
    ];
    // The export still works: only new records fail.
    let ws = Workspace::new(two, &[("a.md", "## A\none")]);
    assert_eq!(ws.export().records.len(), 1);
    ws.refuses(create("## B\ntwo"), "more than one memory source");

    // An earlier source reads the file of the create target.
    let hidden = vec![
        source("all", "*.md", "per_file", json!({})),
        source("facts", "facts.md", "by_heading", target.clone()),
    ];
    let ws = Workspace::new(hidden, &[]);
    ws.refuses(create("## B\ntwo"), "does not read facts.md");

    let ignored = vec![source("notes", "notes/*.md", "per_file", target)];
    let ws = Workspace::new(ignored, &[(".alfignore", "notes/curated-*\n")]);
    ws.refuses(create("new"), ".alfignore excludes notes/curated-");
}

#[test]
fn a_map_that_the_export_refuses() {
    let ws = text_workspace();
    let edits = [create("## A\none"), update_identity("soul", "", "x")];
    for map in ["{", r#"{"version": 2}"#] {
        ws.write(".alf-map.json", map);
        for edit in &edits {
            ws.refuses(edit.clone(), "alf cannot read the workspace");
        }
    }
    fs::remove_file(ws.path.join(".alf-map.json")).unwrap();
    ws.refuses(edits[0].clone(), ".alf-map.json");
}

#[test]
#[cfg(unix)]
fn symbolic_links_and_read_only_files_are_refused() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let outside = TempDir::new().unwrap();
    let ws = Workspace::new(
        vec![
            source(
                "facts",
                "facts.md",
                "by_heading",
                json!({"create_target": true}),
            ),
            source("notes", "notes/*.md", "per_file", json!({})),
        ],
        &[
            ("facts.md", "## A\none"),
            ("notes/a.md", "a"),
            ("real.md", "id"),
        ],
    );
    let exported = ws.export();
    let note = exported.with("a");
    fs::set_permissions(
        ws.path.join("notes/a.md"),
        fs::Permissions::from_mode(0o444),
    )
    .unwrap();
    ws.refuses(update(note, "new"), "read-only");
    ws.refuses(delete(note), "read-only");

    // The export follows a link of the identity file inside the workspace.
    symlink("real.md", ws.path.join("IDENTITY.md")).unwrap();
    assert_eq!(ws.export().identity.as_deref(), Some("id"));
    ws.refuses(
        update_identity("identity_profile", "id", "new"),
        "symbolic link",
    );

    // The export skips each other link, so it is no target.
    let real = outside.path().join("facts.md");
    fs::rename(ws.path.join("facts.md"), &real).unwrap();
    symlink(&real, ws.path.join("facts.md")).unwrap();
    let record = exported.with("## A\none");
    ws.refuses(update(record, "## A\ntwo"), "does not hold the target");
    ws.refuses(create("## B\ntwo"), "symbolic link");
    assert_eq!(fs::read_to_string(&real).unwrap(), "## A\none");
}

// ---------------------------------------------------------------------------
// SQLite rows
// ---------------------------------------------------------------------------

const TABLE: &str = "
    CREATE TABLE memories (id INTEGER PRIMARY KEY, content TEXT, embedding BLOB, note TEXT);
    INSERT INTO memories VALUES (1, 'one', x'01', 'a'), (2, 'two', x'02', 'b'),
                                (3, 'three', x'03', 'c');
    CREATE TABLE other (id INTEGER, content TEXT);
    INSERT INTO other VALUES (1, 'one');";

#[test]
fn rows() {
    for mode in ["delete", "wal"] {
        // The agent can have the database open.
        for open in [false, true] {
            let ws = Workspace::rows(
                json!({"embedding_column": "embedding"}),
                &format!("PRAGMA journal_mode = {mode}; {TABLE}"),
            );
            let agent = open.then(|| {
                let db = ws.db();
                db.query_row("SELECT count(*) FROM memories", [], |_| Ok(()))
                    .unwrap();
                db
            });

            let mut expected = ws.all_rows();
            ws.apply_one(update(ws.export().with("two"), "it's \"new\"\n"), DB);
            let row = &mut expected.get_mut("memories").unwrap()[1];
            row[1] = text("it's \"new\"\n");
            row[2] = Value::Null;
            assert_eq!(ws.all_rows(), expected);

            ws.apply_one(delete(ws.export().with("one")), DB);
            expected.get_mut("memories").unwrap().remove(0);
            assert_eq!(ws.all_rows(), expected);

            ws.apply_one(create("four"), DB);
            expected.get_mut("memories").unwrap().push(vec![
                Value::Integer(4),
                text("four"),
                Value::Null,
                Value::Null,
            ]);
            assert_eq!(ws.all_rows(), expected);

            if let Some(db) = agent {
                let content: String = db
                    .query_row("SELECT content FROM memories WHERE id = 4", [], |r| {
                        r.get(0)
                    })
                    .unwrap();
                assert_eq!(content, "four");
            }
            let found: String = ws
                .db()
                .query_row("PRAGMA journal_mode", [], |row| row.get(0))
                .unwrap();
            assert_eq!(found, mode);
        }
    }
}

/// Without `embedding_column` in the map, alf changes the content only.
#[test]
fn rows_without_an_embedding_column_in_the_map() {
    let ws = Workspace::rows(json!({}), TABLE);
    ws.apply_one(update(ws.export().with("two"), "new"), DB);
    assert_eq!(
        ws.all_rows()["memories"][1],
        [
            Value::Integer(2),
            text("new"),
            Value::Blob(vec![2]),
            text("b")
        ]
    );
}

#[test]
fn row_conflicts_and_gone_rows() {
    let ws = Workspace::rows(json!({}), TABLE);
    let exported = ws.export();
    let record = exported.with("two");
    for mut stale in [update(record, "new"), delete(record)] {
        stale.base_hash = Some(content_hash("older"));
        let current_hash = content_hash("two");
        assert_eq!(ws.refuse(stale), Outcome::NeedsReview { current_hash });
    }
    let mut same = update(record, "two\n");
    same.base_hash = None;
    assert!(matches!(ws.refuse(same), Outcome::AlreadyApplied { .. }));
    ws.refuses(update(record, " "), "the edit has no text");

    ws.db()
        .execute("DELETE FROM memories WHERE id = 2", [])
        .unwrap();
    ws.refuses(update(record, "new"), "does not hold the target");
    assert!(matches!(
        ws.refuse(delete(record)),
        Outcome::AlreadyApplied {
            written_hash: None,
            ..
        }
    ));
}

#[test]
fn a_locked_database_defers_the_edits() {
    let check = |mode: &str, begin: &str| {
        let ws = Workspace::rows(json!({}), &format!("PRAGMA journal_mode = {mode}; {TABLE}"));
        let exported = ws.export();
        let edits = [
            update(exported.with("two"), "new"),
            delete(exported.with("one")),
            create("four"),
        ];
        let rows = ws.all_rows();
        let agent = ws.db();
        agent.execute_batch(begin).unwrap();
        let mut reader = agent.prepare("SELECT * FROM other").unwrap();
        let mut cursor = reader.query([]).unwrap();
        cursor.next().unwrap();

        let start = Instant::now();
        for outcome in ws.apply(&edits) {
            let Outcome::Deferred { reason } = outcome else {
                panic!("{outcome:?}");
            };
            assert!(reason.contains("database is locked"), "{reason}");
        }
        // Only the first edit waits.
        assert!(start.elapsed() < Duration::from_secs(9), "{begin}");

        drop(cursor);
        drop(reader);
        agent.execute_batch("ROLLBACK").unwrap();
        assert_eq!(ws.all_rows(), rows);
        for outcome in ws.apply(&edits) {
            assert!(matches!(outcome, Outcome::Applied { .. }), "{outcome:?}");
        }
    };
    std::thread::scope(|scope| {
        for (mode, begin) in [
            ("delete", "BEGIN EXCLUSIVE"),
            ("delete", "BEGIN IMMEDIATE"),
            ("wal", "BEGIN IMMEDIATE"),
            // A reader stops the commit.
            ("delete", "BEGIN; SELECT * FROM other"),
        ] {
            scope.spawn(move || check(mode, begin));
        }
    });
}

/// The agent changes the row between the first read and the transaction.
#[test]
fn the_base_is_compared_inside_the_transaction() {
    let ws = Workspace::rows(json!({}), &format!("PRAGMA journal_mode = wal; {TABLE}"));
    let exported = ws.export();
    let agent = ws.db();
    agent
        .execute_batch("BEGIN IMMEDIATE; UPDATE memories SET content = 'agent' WHERE id = 2")
        .unwrap();
    let agent = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        agent.execute_batch("COMMIT").unwrap();
    });
    let outcome = ws.apply(&[update(exported.with("two"), "new")]).remove(0);
    agent.join().unwrap();
    let current_hash = content_hash("agent");
    assert_eq!(outcome, Outcome::NeedsReview { current_hash });
    assert_eq!(ws.all_rows()["memories"][1][1], text("agent"));
}

#[test]
#[cfg(unix)]
fn a_read_only_or_linked_database_is_refused() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let ws = Workspace::rows(json!({}), TABLE);
    let exported = ws.export();
    let edits = [
        update(exported.with("two"), "new"),
        delete(exported.with("two")),
        create("four"),
    ];
    let db = ws.path.join(DB);
    fs::set_permissions(&db, fs::Permissions::from_mode(0o444)).unwrap();
    for edit in &edits {
        ws.refuses(edit.clone(), "read-only");
    }
    fs::set_permissions(&db, fs::Permissions::from_mode(0o644)).unwrap();

    // A link of a sidecar file.
    let outside = TempDir::new().unwrap();
    let link = ws.path.join(format!("{DB}-journal"));
    symlink(outside.path().join("x"), &link).unwrap();
    for edit in &edits {
        ws.refuses(edit.clone(), "symbolic link");
    }
    fs::remove_file(link).unwrap();

    // The export skips a linked database, so its rows are no targets.
    let real = outside.path().join("brain.db");
    fs::rename(&db, &real).unwrap();
    symlink(&real, &db).unwrap();
    ws.refuses(edits[0].clone(), "does not hold the target");
    ws.refuses(edits[2].clone(), "symbolic link");
}

/// The database refuses a write, or a write would change more than its row.
#[test]
fn rows_that_alf_cannot_change_alone() {
    let guard = "CREATE TRIGGER t BEFORE UPDATE ON memories BEGIN SELECT RAISE(ABORT, 'no'); END;
                 CREATE TRIGGER d BEFORE DELETE ON memories BEGIN SELECT RAISE(ABORT, 'no'); END;
                 CREATE TRIGGER i BEFORE INSERT ON memories BEGIN SELECT RAISE(ABORT, 'no'); END;";
    let log = "CREATE TRIGGER t AFTER UPDATE ON memories BEGIN INSERT INTO other VALUES (2, 'x'); END;
               CREATE TRIGGER d AFTER DELETE ON memories BEGIN DELETE FROM other; END;
               CREATE TRIGGER i AFTER INSERT ON memories BEGIN INSERT INTO other VALUES (2, 'x'); END;";
    let ignore = guard.replace("RAISE(ABORT, 'no')", "RAISE(IGNORE)");
    // Each trigger changes another row of the same table.
    let same_table = "
        CREATE TRIGGER t AFTER UPDATE ON memories BEGIN UPDATE memories SET note = 'x' WHERE id = 3; END;
        CREATE TRIGGER d AFTER DELETE ON memories BEGIN DELETE FROM memories WHERE id = 3; END;
        CREATE TRIGGER i AFTER INSERT ON memories BEGIN UPDATE memories SET note = 'x' WHERE id = 3; END;";
    // A log table that the count of changed rows alone would not show as another
    // table, because it is WITHOUT ROWID.
    let keyed_log = "CREATE TABLE \"a \"\"log\" (id INTEGER PRIMARY KEY, old TEXT) WITHOUT ROWID;
        INSERT INTO \"a \"\"log\" VALUES (1, ''), (2, ''), (3, '');
        CREATE TRIGGER t AFTER UPDATE ON memories BEGIN UPDATE \"a \"\"log\" SET old = old.content WHERE id = 2; END;
        CREATE TRIGGER d AFTER DELETE ON memories BEGIN UPDATE \"a \"\"log\" SET old = old.content WHERE id = 2; END;
        CREATE TRIGGER i AFTER INSERT ON memories BEGIN DELETE FROM \"a \"\"log\"; END;";
    for (more, part) in [
        (guard, "no"),
        (ignore.as_str(), "change 0 rows"),
        (log, "change the table \"other\""),
        (keyed_log, "change the table \"a \"log\""),
        (same_table, "other rows of the table \"memories\""),
    ] {
        let ws = Workspace::rows(json!({}), &format!("{TABLE}{more}"));
        let exported = ws.export();
        ws.refuses(update(exported.with("two"), "new"), part);
        ws.refuses(delete(exported.with("two")), part);
        ws.refuses(create("four"), part);
    }

    // Rows that refer to the target.
    for (action, part) in [
        ("", "FOREIGN KEY"),
        ("ON DELETE CASCADE", "change the table \"tags\""),
        ("ON DELETE SET NULL", "change the table \"tags\""),
        ("DEFERRABLE INITIALLY DEFERRED", "FOREIGN KEY"),
    ] {
        let ws = Workspace::rows(
            json!({}),
            &format!(
                "{TABLE} CREATE TABLE tags (memory INTEGER REFERENCES memories(id) {action});
                 INSERT INTO tags VALUES (2);"
            ),
        );
        let exported = ws.export();
        ws.refuses(delete(exported.with("two")), part);
        ws.apply_one(update(exported.with("two"), "new"), DB);
        ws.apply_one(delete(exported.with("one")), DB);
    }

    // Constraints. `ON CONFLICT REPLACE` must not remove the other row.
    for (column, part) in [
        ("content TEXT UNIQUE ON CONFLICT REPLACE", "UNIQUE"),
        ("content TEXT CHECK (length(content) < 6)", "CHECK"),
        // The column changes the text.
        ("content NUMERIC", "does not store the new text unchanged"),
    ] {
        let ws = Workspace::rows(
            json!({}),
            &format!(
                "CREATE TABLE memories (id INTEGER PRIMARY KEY, {column}, nfc TEXT);
                 INSERT INTO memories VALUES (1, 'one', ''), (2, 'two', ''), (3, '1e3 x', '');"
            ),
        );
        let new = match part {
            "UNIQUE" => "one",
            "CHECK" => "too long",
            _ => "1e3",
        };
        ws.refuses(update(ws.export().with("two"), new), part);
        if part != "UNIQUE" {
            ws.refuses(create(new), part);
        }
    }
    let ws = Workspace::rows(
        json!({"embedding_column": "embedding"}),
        "CREATE TABLE memories (id INTEGER PRIMARY KEY, content TEXT, embedding BLOB NOT NULL);
         INSERT INTO memories VALUES (1, 'one', x'01');",
    );
    ws.refuses(update(ws.export().with("one"), "new"), "NOT NULL");
    ws.refuses(create("new"), "NOT NULL");
    let ws = Workspace::rows(json!({"embedding_column": "typo"}), TABLE);
    ws.refuses(update(ws.export().with("one"), "new"), "typo");
}

/// A full-text index that triggers keep: the search finds the new text only.
#[test]
fn full_text_indexes() {
    let fts5 = |options: &str| {
        format!(
            "CREATE VIRTUAL TABLE f USING fts5(content, {options});
             CREATE TRIGGER i AFTER INSERT ON memories BEGIN
               INSERT INTO f(rowid, content) VALUES (new.id, new.content); END;
             CREATE TRIGGER d AFTER DELETE ON memories BEGIN
               INSERT INTO f(f, rowid, content) VALUES ('delete', old.id, old.content); END;
             CREATE TRIGGER t AFTER UPDATE ON memories BEGIN
               INSERT INTO f(f, rowid, content) VALUES ('delete', old.id, old.content);
               INSERT INTO f(rowid, content) VALUES (new.id, new.content); END;
             INSERT INTO f(rowid, content) SELECT id, content FROM memories;"
        )
    };
    let fts4 = "CREATE VIRTUAL TABLE f USING fts4(content='memories', content);
        CREATE TRIGGER bu BEFORE UPDATE ON memories BEGIN DELETE FROM f WHERE docid = old.id; END;
        CREATE TRIGGER bd BEFORE DELETE ON memories BEGIN DELETE FROM f WHERE docid = old.id; END;
        CREATE TRIGGER au AFTER UPDATE ON memories BEGIN
          INSERT INTO f(docid, content) VALUES (new.id, new.content); END;
        CREATE TRIGGER ai AFTER INSERT ON memories BEGIN
          INSERT INTO f(docid, content) VALUES (new.id, new.content); END;
        INSERT INTO f(f) VALUES ('rebuild');";
    let simple_check = "INSERT INTO f(f) VALUES ('integrity-check')";
    for (index, check) in [
        // The rank 1 compares the index with the content table.
        (
            fts5("content=memories, content_rowid=id"),
            "INSERT INTO f(f, rank) VALUES ('integrity-check', 1)",
        ),
        (fts5("content=''"), simple_check),
        (fts4.to_string(), simple_check),
    ] {
        for mode in ["delete", "wal"] {
            let ws = Workspace::rows(
                json!({}),
                &format!("PRAGMA journal_mode = {mode}; {TABLE} {index}"),
            );
            let search = |word: &str| -> Vec<i64> {
                let db = ws.db();
                db.execute(check, []).unwrap();
                let mut statement = db.prepare("SELECT rowid FROM f WHERE f MATCH ?1").unwrap();
                let rows = statement.query_map([word], |row| row.get(0)).unwrap();
                rows.map(Result::unwrap).collect()
            };
            assert_eq!(search("two"), [2]);
            ws.apply_one(update(ws.export().with("two"), "fresh words"), DB);
            assert_eq!((search("two"), search("fresh")), (vec![], vec![2]));
            ws.apply_one(create("created"), DB);
            assert_eq!(search("created"), [4]);
            ws.apply_one(delete(ws.export().with("one")), DB);
            assert_eq!(search("one"), Vec::<i64>::new());
            assert_eq!(search("three"), [3]);
        }
    }

    // An ordinary table next to the index is still refused.
    let index = fts5("content=memories, content_rowid=id");
    let log =
        "CREATE TRIGGER l AFTER UPDATE ON memories BEGIN INSERT INTO other VALUES (2, 'x'); END;";
    let ws = Workspace::rows(json!({}), &format!("{TABLE} {index} {log}"));
    ws.refuses(
        update(ws.export().with("two"), "new"),
        "change the table \"other\"",
    );
    // The content table of an index is no memory table.
    let ws = Workspace::rows(
        json!({"table": "f_content", "content_column": "c0"}),
        "CREATE VIRTUAL TABLE f USING fts5(content); INSERT INTO f VALUES ('one');",
    );
    ws.refuses(
        update(ws.export().with("one"), "new"),
        "belongs to a virtual table",
    );
}

#[test]
fn triggers_that_change_only_the_row_of_the_edit() {
    for end in ["", "WITHOUT ROWID"] {
        let ws = Workspace::rows(
            json!({}),
            &format!(
                "CREATE TABLE memories (id TEXT PRIMARY KEY, content TEXT, updated_at TEXT) {end};
                 CREATE TABLE log (id INTEGER PRIMARY KEY, content TEXT);
                 INSERT INTO memories VALUES ('a', 'one', 'old'), ('b', 'two', 'old');
                 CREATE TRIGGER t AFTER UPDATE ON memories BEGIN
                   UPDATE memories SET updated_at = 'now' WHERE id = new.id; END;
                 CREATE TRIGGER i AFTER INSERT ON memories BEGIN
                   UPDATE memories SET updated_at = 'now' WHERE id = new.id; END;
                 CREATE TRIGGER l AFTER UPDATE ON memories WHEN new.content = 'logged' BEGIN
                   INSERT INTO log(content) VALUES (new.content); END;"
            ),
        );
        ws.apply_one(update(ws.export().with("two"), "new"), DB);
        let edit = create("three");
        let id = edit.id.to_string();
        ws.apply_one(edit, DB);
        let rows = &ws.all_rows()["memories"];
        assert!(rows.contains(&vec![text("a"), text("one"), text("old")]));
        assert!(rows.contains(&vec![text("b"), text("new"), text("now")]));
        assert!(rows.contains(&vec![text(&id), text("three"), text("now")]));
        // The trigger for the log can run, and for this text it does.
        ws.refuses(
            update(ws.export().with("new"), "logged"),
            "change the table \"log\"",
        );
    }

    // SQLite keeps the counter of the key.
    let ws = Workspace::rows(
        json!({}),
        "CREATE TABLE memories (id INTEGER PRIMARY KEY AUTOINCREMENT, content TEXT);
         INSERT INTO memories (content) VALUES ('one'), ('two');
         DELETE FROM memories WHERE id = 2;",
    );
    ws.apply_one(create("three"), DB);
    assert_eq!(
        ws.all_rows()["memories"][1],
        [Value::Integer(3), text("three")]
    );
}

#[test]
fn kinds_of_tables() {
    let change = |ws: &Workspace| {
        ws.apply_one(update(ws.export().with("two"), "new"), DB);
        ws.apply_one(delete(ws.export().with("new")), DB);
    };
    // A text key. The new row gets the ID of the edit.
    for end in ["", "WITHOUT ROWID", "STRICT"] {
        let ws = Workspace::rows(
            json!({}),
            &format!(
                "CREATE TABLE memories (id TEXT PRIMARY KEY COLLATE NOCASE, content TEXT) {end};
                 INSERT INTO memories VALUES ('a', 'one'), ('b', 'two');"
            ),
        );
        change(&ws);
        let edit = create("three");
        let id = edit.id.to_string();
        ws.apply_one(edit, DB);
        assert!(ws.all_rows()["memories"].contains(&vec![text(&id), text("three")]));
    }

    // The key of the map names one row in each of these tables, so a change is
    // possible. A new row is not: alf cannot make its key.
    let cannot = "only when the id_column";
    for (table, id_column, part) in [
        ("(id INTEGER, content TEXT)", "id", cannot),
        (
            "(id INTEGER, content TEXT, PRIMARY KEY (id, content))",
            "id",
            cannot,
        ),
        ("(id INTEGER UNIQUE, content TEXT)", "id", cannot),
        ("(id INTEGER, content TEXT)", "rowid", cannot),
        (
            "(id BLOB PRIMARY KEY, content TEXT)",
            "id",
            "must be INTEGER or TEXT",
        ),
        (
            "(id INT PRIMARY KEY, content TEXT)",
            "id",
            "must be INTEGER or TEXT",
        ),
        (
            "(id INTEGER PRIMARY KEY DESC, content TEXT)",
            "id",
            "have 0 rows",
        ),
        (
            "(id INTEGER PRIMARY KEY, content BLOB)",
            "id",
            "holds no text",
        ),
        (
            "(id INTEGER PRIMARY KEY, content TEXT, kind TEXT NOT NULL DEFAULT 'x')",
            "id",
            "",
        ),
    ] {
        let ws = Workspace::rows(
            json!({"id_column": id_column}),
            &format!(
                "CREATE TABLE memories {table};
                 INSERT INTO memories (id, content) VALUES (1, 'one'), (2, 'two');"
            ),
        );
        if part.is_empty() {
            ws.apply_one(create("three"), DB);
        } else {
            ws.refuses(create("three"), part);
        }
        change(&ws);
    }

    // The export reads no view, no missing table, and no missing database.
    let ws = Workspace::rows(
        json!({"table": "v"}),
        &format!("{TABLE} CREATE VIEW v AS SELECT * FROM memories;"),
    );
    assert_eq!(ws.export().records.len(), 0);
    ws.refuses(create("three"), "no ordinary table");
    let ws = Workspace::rows(json!({"table": "gone"}), TABLE);
    ws.refuses(create("three"), "no ordinary table");
    let ws = Workspace::new(vec![rows_source(json!({}))], &[]);
    ws.refuses(create("three"), "does not exist: alf does not make one");
    assert!(!ws.path.join("data").exists());
}

#[test]
fn keys_that_differ_only_in_case() {
    let ws = Workspace::rows(
        json!({}),
        "CREATE TABLE memories (id TEXT COLLATE NOCASE, content TEXT);
         INSERT INTO memories VALUES ('a', 'one'), ('A', 'two');",
    );
    ws.apply_one(update(ws.export().with("two"), "new"), DB);
    ws.apply_one(delete(ws.export().with("one")), DB);
    assert_eq!(ws.all_rows()["memories"], [[text("A"), text("new")]]);
}

#[test]
fn generated_columns() {
    // SQLite keeps the other generated columns of the row current.
    let ws = Workspace::rows(
        json!({}),
        "CREATE TABLE memories (id INTEGER PRIMARY KEY, content TEXT,
           size INTEGER GENERATED ALWAYS AS (length(content)) STORED);
         INSERT INTO memories (content) VALUES ('one'), ('two');",
    );
    ws.apply_one(update(ws.export().with("two"), "longer"), DB);
    assert_eq!(ws.all_rows()["memories"][1][2], Value::Integer(6));

    let ws = Workspace::rows(
        json!({}),
        "CREATE TABLE memories (id INTEGER PRIMARY KEY, body TEXT,
           content TEXT GENERATED ALWAYS AS (upper(body)));
         INSERT INTO memories (body) VALUES ('one');",
    );
    ws.refuses(update(ws.export().with("ONE"), "new"), "generated column");
    ws.refuses(create("new"), "generated column");

    // The key comes from the content, so the record would get another ID.
    let ws = Workspace::rows(
        json!({}),
        "CREATE TABLE memories (content TEXT, id TEXT GENERATED ALWAYS AS (upper(content)));
         INSERT INTO memories (content) VALUES ('one');",
    );
    ws.refuses(update(ws.export().with("one"), "new"), "have 0 rows");
}

#[test]
fn content_that_is_not_text() {
    let ws = Workspace::rows(
        json!({}),
        "CREATE TABLE memories (id INTEGER PRIMARY KEY, content);
         INSERT INTO memories VALUES (1, NULL), (2, 42), (3, x'6162'), (4, 'text');",
    );
    let exported = ws.export();
    for content in ["42", "ab"] {
        ws.refuses(update(exported.with(content), "new"), "is not text");
        ws.apply_one(delete(exported.with(content)), DB);
    }
    ws.apply_one(update(exported.with(""), "new"), DB);
    assert_eq!(ws.all_rows()["memories"][0][1], text("new"));
}

/// The rows of two databases of one source can have equal keys.
#[test]
fn two_databases_of_one_source() {
    let mut rows = rows_source(json!({}));
    rows["glob"] = json!("data/*");
    let ws = Workspace::new(vec![rows], &[("data/x", "")]);
    fs::remove_file(ws.path.join("data/x")).unwrap();
    let wal = format!("PRAGMA journal_mode = wal; {TABLE}");
    ws.db().execute_batch(&wal).unwrap();
    // This connection keeps the sidecar files, which the glob matches too.
    let second = Connection::open(ws.path.join("data/second.db")).unwrap();
    second.execute_batch(&wal).unwrap();
    let before = ws.all_rows();
    let exported = ws.export();
    let record = exported
        .records
        .iter()
        .find(|r| r.source.origin_file.as_deref() == Some("data/second.db") && r.content == "two")
        .unwrap();
    ws.apply_one(update(record, "new"), "data/second.db");
    assert_eq!(ws.all_rows(), before);
    ws.refuses(create("four"), "data/*");
}
