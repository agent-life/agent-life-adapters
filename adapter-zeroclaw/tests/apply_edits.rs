//! Approved edits against a live ZeroClaw install (specification Section 6.5).
//!
//! The oracle is the real export: after each edit it must show the
//! `written_hash` of the result at the target, and every other record, every
//! other byte, and every other row unchanged. The databases have the schema
//! that a real ZeroClaw install wrote (`testkit/captured/`).

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use adapter_zeroclaw::ZeroClawAdapter;
use alf_core::{
    content_hash, Adapter, AgentBinding, AlfReader, Edit, Layer, MemoryRecord, Operation, Outcome,
};
use chrono::DateTime;
use pretty_assertions::assert_eq;
use rusqlite::types::Value;
use rusqlite::{params, Connection};
use tempfile::TempDir;
use uuid::Uuid;
use walkdir::WalkDir;

mod common;

const AGENT: Uuid = Uuid::from_u128(0xA3);
const DB: &str = "data/memory/brain.db";
const V082: &str = include_str!("../testkit/captured/brain.db.schema.sql");
const V091: &str = include_str!("../testkit/captured/brain.db.schema-0.9.1.sql");
const SQLITE: &str = "[memory]\nbackend = \"sqlite\"\n";
const MARKDOWN: &str = "[memory]\nbackend = \"markdown\"\n";
const OLD_TIME: &str = "2026-01-15T10:00:00.123456789+00:00";

struct Install {
    _tmp: TempDir,
    path: PathBuf,
}

/// What an export of one agent shows.
#[derive(Debug, PartialEq)]
struct Exported {
    records: Vec<MemoryRecord>,
    identity: BTreeMap<&'static str, String>,
    user: Option<String>,
}

impl Exported {
    /// The content hash of each record, by its ID.
    fn hashes(&self) -> BTreeMap<String, String> {
        self.records
            .iter()
            .map(|r| (r.id.to_string(), content_hash(&r.content)))
            .collect()
    }

    fn with(&self, content: &str) -> &MemoryRecord {
        self.records.iter().find(|r| r.content == content).unwrap()
    }

    /// The contents in a fixed order: a write can change the ID of a Markdown
    /// record.
    fn contents(&self) -> Vec<&str> {
        let mut contents: Vec<_> = self.records.iter().map(|r| r.content.trim_end()).collect();
        contents.sort();
        contents
    }
}

/// Every table and its rows.
type Rows = BTreeMap<String, Vec<Vec<Value>>>;

impl Install {
    fn new(config: &str, files: &[(&str, &str)]) -> Self {
        common::isolate_home();
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("zeroclaw");
        fs::create_dir(&path).unwrap();
        let install = Self { _tmp: tmp, path };
        install.write("config.toml", config);
        for (name, text) in files {
            install.write(name, text);
        }
        install
    }

    /// An install with the agents `a` and `b` in one database.
    fn rows(schema: &str) -> Self {
        Self::rows_at(schema, DB)
    }

    fn rows_at(schema: &str, database: &str) -> Self {
        let install = Self::new(SQLITE, &[]);
        let file = install.path.join(database);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let db = Connection::open(file).unwrap();
        // SQLite makes the shadow tables of the full-text index itself.
        let ddl: Vec<&str> = schema
            .lines()
            .filter(|line| !line.contains("EXISTS 'memories_fts_"))
            .collect();
        db.execute_batch("PRAGMA journal_mode = WAL").unwrap();
        db.execute_batch(&ddl.join("\n")).unwrap();
        db.execute_batch(
            "INSERT INTO agents VALUES ('id-a', 'a', '2026-01-01'), ('id-b', 'b', '2026-01-02')",
        )
        .unwrap();
        for (id, key, content, category, agent) in [
            (uuid(1), "deploy", "ships on zebra days", "core", "id-a"),
            (uuid(2), "steps", "run the walrus test", "procedure", "id-a"),
            ("text-id".into(), "team", "a shared note", "team", "id-a"),
            (uuid(4), "user_msg_1", "hello", "conversation", "id-a"),
            (uuid(5), "event", "met Sam", "episodic", "id-a"),
            (uuid(6), "deploy", "ships on zebra days", "core", "id-b"),
            (uuid(7), "log", "tested unit 7", "daily", "id-a"),
        ] {
            db.execute(
                "INSERT INTO memories (id, key, content, category, embedding, created_at, \
                 updated_at, session_id, importance, agent_id) \
                 VALUES (?1, ?2, ?3, ?4, zeroblob(512), ?5, ?5, 's1', 0.8, ?6)",
                params![id, key, content, category, OLD_TIME, agent],
            )
            .unwrap();
        }
        install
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

    fn binding(&self, alias: &str) -> AgentBinding {
        let agents = ZeroClawAdapter.discover_agents(&self.path).unwrap();
        agents
            .into_iter()
            .find(|binding| binding.runtime_agent == alias)
            .unwrap()
    }

    fn export(&self, alias: &str) -> Exported {
        let out = TempDir::new().unwrap();
        let archive = out.path().join("out.alf");
        ZeroClawAdapter
            .export_agent(&self.binding(alias), AGENT, &archive)
            .unwrap();
        let mut reader = AlfReader::new(fs::File::open(&archive).unwrap()).unwrap();
        let prose = reader.read_identity().unwrap().and_then(|i| i.prose);
        let mut identity = BTreeMap::new();
        if let Some(prose) = prose {
            for (key, text) in [
                ("soul", prose.soul),
                ("identity_profile", prose.identity_profile),
                ("operating_instructions", prose.operating_instructions),
            ] {
                identity.extend(text.map(|text| (key, text)));
            }
        }
        let principals = reader.read_principals().unwrap();
        Exported {
            records: reader.read_all_memory().unwrap(),
            identity,
            user: principals
                .and_then(|mut doc| doc.principals.remove(0).profile.prose?.user_profile),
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
                (
                    name.to_str().unwrap().to_string(),
                    fs::read(e.path()).unwrap(),
                )
            })
            .collect()
    }

    /// Every row of the database, also of the full-text index.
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
                let mut statement = db.prepare(&format!("SELECT * FROM \"{table}\"")).unwrap();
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

    /// The keys that the keyword search finds, with the agent of each.
    fn search(&self, word: &str) -> Vec<(String, String)> {
        let db = self.db();
        // The index has to agree with the table.
        db.execute_batch("INSERT INTO memories_fts(memories_fts) VALUES ('integrity-check')")
            .unwrap();
        let mut statement = db
            .prepare(
                "SELECT m.key, m.agent_id FROM memories_fts f JOIN memories m \
                 ON m.rowid = f.rowid WHERE memories_fts MATCH ?1 ORDER BY m.rowid",
            )
            .unwrap();
        let rows = statement
            .query_map([word], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap();
        rows.map(Result::unwrap).collect()
    }

    fn apply(&self, alias: &str, edits: &[Edit]) -> Vec<Outcome> {
        let results = ZeroClawAdapter
            .apply_edits(&self.binding(alias), AGENT, edits)
            .unwrap();
        assert_eq!(
            results.iter().map(|r| r.edit_id).collect::<Vec<_>>(),
            edits.iter().map(|e| e.id).collect::<Vec<_>>()
        );
        results.into_iter().map(|r| r.outcome).collect()
    }

    /// Apply one edit that must write `file` first. Returns the target key and
    /// the written hash.
    fn applies(&self, alias: &str, edit: Edit, file: &str) -> (String, Option<String>) {
        match self.apply(alias, &[edit]).remove(0) {
            Outcome::Applied {
                target_key,
                written_hash,
                wrote,
            } => {
                assert_eq!(wrote[0], self.path.join(file));
                (target_key, written_hash)
            }
            other => panic!("not applied: {other:?}"),
        }
    }

    /// Apply one edit that must write nothing.
    fn writes_nothing(&self, alias: &str, edit: Edit) -> Outcome {
        let before = (self.bytes(), self.all_rows());
        let outcome = self.apply(alias, &[edit]).remove(0);
        assert_eq!((self.bytes(), self.all_rows()), before);
        outcome
    }

    #[track_caller]
    fn refuses(&self, alias: &str, edit: Edit, part: &str) {
        match self.writes_nothing(alias, edit) {
            Outcome::Failed { reason } => assert!(reason.contains(part), "{reason}"),
            other => panic!("not failed: {other:?}"),
        }
    }
}

fn uuid(n: u128) -> String {
    Uuid::from_u128(n).to_string()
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

fn replace(layer: Layer, key: &str, base: &str, content: &str) -> Edit {
    Edit {
        base_hash: Some(content_hash(base)),
        ..edit(layer, Operation::Update, Some(key), Some(content))
    }
}

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

/// The rows of `memories` and of the other tables, without the full-text index.
fn without_index(mut rows: Rows) -> (Vec<Vec<Value>>, Rows) {
    rows.retain(|table, _| !table.starts_with("memories_fts"));
    (rows.remove("memories").unwrap(), rows)
}

#[test]
fn rows() {
    for schema in [V082, V091] {
        let install = Install::rows(schema);
        let exported = install.export("a");
        let other_agent = install.export("b");
        let (mut memories, others) = without_index(install.all_rows());
        assert_eq!(install.search("zebra").len(), 2);

        // A native ID that is no UUID: the record ID of the export is a hash.
        for (index, old) in [(0, "ships on zebra days"), (2, "a shared note")] {
            let new = format!("ships on\nheron days {index} \n");
            let record = exported.with(old);
            let (key, hash) = install.applies("a", update(record, &new), DB);
            assert_eq!(key, record.id.to_string());
            assert_eq!(hash, Some(content_hash(&new)));

            let after = install.export("a");
            assert_eq!(after.hashes()[&key], content_hash(&new));
            let (rows, _) = without_index(install.all_rows());
            // The time has the format of ZeroClaw.
            let Value::Text(time) = &rows[index][6] else {
                panic!("{rows:?}");
            };
            let time_parsed = DateTime::parse_from_rfc3339(time).unwrap();
            assert_eq!(time_parsed.to_rfc3339(), *time);
            assert!(time_parsed > DateTime::parse_from_rfc3339(OLD_TIME).unwrap());
            memories[index][2] = text(&new);
            memories[index][4] = Value::Null;
            memories[index][6] = text(time);
            assert_eq!(rows, memories);
        }
        let found = |key: &str, agent: &str| vec![(key.to_string(), agent.to_string())];
        assert_eq!(install.search("zebra"), found("deploy", "id-b"));
        assert_eq!(install.search("heron").len(), 2);

        let (key, hash) = install.applies("a", delete(exported.with("run the walrus test")), DB);
        assert_eq!(hash, None);
        assert!(!install.export("a").hashes().contains_key(&key));
        assert_eq!(install.search("walrus"), []);
        memories.remove(1);

        let new = create("prefers falcon reports");
        let (key, hash) = install.applies("a", new.clone(), DB);
        assert_eq!(key, new.id.to_string());
        assert_eq!(hash, new.content_hash);
        let record = install.export("a").with("prefers falcon reports").clone();
        assert_eq!(record.id, new.id);
        assert_eq!(record.memory_type, alf_core::MemoryType::Semantic);
        assert_eq!(
            install.search("falcon"),
            found(&format!("curated-{}", new.id), "id-a")
        );
        let (rows, others_after) = without_index(install.all_rows());
        let row = &rows[rows.len() - 1];
        assert_eq!(row[3], text("core"));
        assert_eq!(row[4], Value::Null);
        assert_eq!(row[5], row[6]);
        // No session, the default namespace and importance, not replaced.
        assert_eq!(
            row[7..12],
            [
                Value::Null,
                text("default"),
                Value::Real(0.5),
                Value::Null,
                text("id-a"),
            ]
        );
        assert_eq!(rows[..rows.len() - 1], memories);
        assert_eq!(others_after, others);

        // The same create again, after a crash before the report.
        let already = Outcome::AlreadyApplied {
            target_key: key,
            written_hash: hash,
        };
        assert_eq!(install.writes_nothing("a", new), already);

        assert_eq!(install.export("b"), other_agent);
        let mode: String = install
            .db()
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
    }
}

#[test]
fn row_conflicts_and_gone_rows() {
    let install = Install::rows(V091);
    let exported = install.export("a");
    let record = exported.with("ships on zebra days");
    let (edit, removal) = (update(record, "new"), delete(record));
    let key = record.id.to_string();
    let set = "UPDATE memories SET content = ?1 WHERE id = ?2";

    install.db().execute(set, params!["agent", key]).unwrap();
    let current_hash = content_hash("agent");
    for edit in [&edit, &removal] {
        assert_eq!(
            install.writes_nothing("a", edit.clone()),
            Outcome::NeedsReview {
                current_hash: current_hash.clone()
            }
        );
    }

    install.db().execute(set, params!["new\n", key]).unwrap();
    let already = Outcome::AlreadyApplied {
        target_key: key.clone(),
        written_hash: Some(content_hash("new")),
    };
    assert_eq!(install.writes_nothing("a", edit.clone()), already);

    install
        .db()
        .execute("DELETE FROM memories WHERE id = ?1", [&key])
        .unwrap();
    install.refuses("a", edit, "does not hold the target");
    let gone = Outcome::AlreadyApplied {
        target_key: key,
        written_hash: None,
    };
    assert_eq!(install.writes_nothing("a", removal), gone);
    install.refuses("a", update(record, " \n"), "does not hold the target");
}

/// The shared database holds a row of another agent with the same key and text.
#[test]
fn a_row_of_another_agent_is_no_target() {
    let install = Install::rows(V091);
    let exported = install.export("b");
    let record = exported.with("ships on zebra days");
    install.refuses("a", update(record, "new"), "does not hold the target");
    assert!(matches!(
        install.writes_nothing("a", delete(record)),
        Outcome::AlreadyApplied { .. }
    ));

    // The same text in two agents: a create looks only at its own agent.
    let new = create("only in b");
    install.applies("b", new.clone(), DB);
    let own = create("only in b");
    let (key, _) = install.applies("a", own.clone(), DB);
    assert_eq!(key, own.id.to_string());
}

#[test]
fn rows_that_alf_does_not_change() {
    let install = Install::rows(V091);
    install
        .db()
        .execute_batch(
            "INSERT INTO memories (id, key, content, created_at, updated_at, agent_id, \
             superseded_by, principal_id) VALUES \
             ('old', 'old', 'replaced', '', '', 'id-a', 'text-id', NULL), \
             ('00000000-0000-0000-0000-000000000009', 'p|3:sam', 'of Sam', '', '', 'id-a', \
              NULL, 'sam')",
        )
        .unwrap();
    let mut exported = install.export("a");
    // An older alf exported the private row.
    let mut private = exported.with("hello").clone();
    private.id = Uuid::from_u128(9);
    private.content = "of Sam".to_string();
    exported.records.push(private);
    for (content, part) in [
        ("hello", "category `conversation`"),
        ("met Sam", "category `episodic`"),
        ("tested unit 7", "category `daily`"),
        ("of Sam", "private to one person"),
    ] {
        install.refuses("a", update(exported.with(content), "new"), part);
        install.refuses("a", delete(exported.with(content)), part);
    }
    let replaced = exported.with("replaced");
    install.refuses("a", update(replaced, "new"), "with a newer one");
    install.refuses("a", update(replaced, " \n"), "no text");
    install.applies("a", delete(replaced), DB);

    // Such a row is not the curated copy of its text.
    for content in ["hello", "met Sam", "tested unit 7", "of Sam"] {
        let new = create(content);
        let (key, _) = install.applies("a", new.clone(), DB);
        assert_eq!(key, new.id.to_string());
    }

    // The agent changed the new row before the result got to the service.
    let new = create("first");
    let (key, _) = install.applies("a", new.clone(), DB);
    install
        .db()
        .execute("UPDATE memories SET content = 'x' WHERE id = ?1", [key])
        .unwrap();
    install.refuses("a", new, "exists already");
}

#[test]
fn a_locked_database_defers_the_edits() {
    let install = Install::rows(V091);
    let exported = install.export("a");
    let edits = [
        update(exported.with("ships on zebra days"), "new"),
        delete(exported.with("run the walrus test")),
        create("four"),
    ];
    let rows = install.all_rows();
    let agent = install.db();
    agent.execute_batch("BEGIN IMMEDIATE").unwrap();
    let start = Instant::now();
    for outcome in install.apply("a", &edits) {
        let Outcome::Deferred { reason } = outcome else {
            panic!("{outcome:?}");
        };
        assert!(reason.contains("database is locked"), "{reason}");
    }
    // Only the first edit waits.
    assert!(start.elapsed() < Duration::from_secs(9));

    agent.execute_batch("ROLLBACK").unwrap();
    assert_eq!(install.all_rows(), rows);
    // An agent that has the database open, and reads, stops no edit.
    let mut statement = agent.prepare("SELECT * FROM memories").unwrap();
    let mut cursor = statement.query([]).unwrap();
    cursor.next().unwrap();
    for outcome in install.apply("a", &edits) {
        assert!(matches!(outcome, Outcome::Applied { .. }), "{outcome:?}");
    }
}

/// The agent changes the row between the first read and the transaction.
#[test]
fn the_base_is_compared_inside_the_transaction() {
    let install = Install::rows(V091);
    let exported = install.export("a");
    let agent = install.db();
    agent
        .execute_batch("BEGIN IMMEDIATE; UPDATE memories SET content = 'agent' WHERE key = 'steps'")
        .unwrap();
    let agent = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        agent.execute_batch("COMMIT").unwrap();
    });
    let edit = update(exported.with("run the walrus test"), "new");
    let outcome = install.apply("a", &[edit]).remove(0);
    agent.join().unwrap();
    let current_hash = content_hash("agent");
    assert_eq!(outcome, Outcome::NeedsReview { current_hash });
}

#[test]
fn a_change_of_another_row_rolls_back() {
    let install = Install::rows(V091);
    install
        .db()
        .execute_batch(
            "CREATE TRIGGER extra AFTER UPDATE ON memories WHEN new.agent_id = 'id-a' BEGIN \
             UPDATE memories SET importance = 0 WHERE agent_id = 'id-b'; END",
        )
        .unwrap();
    let exported = install.export("a");
    let edit = update(exported.with("ships on zebra days"), "new");
    install.refuses("a", edit, "would change other rows");
}

#[test]
#[cfg(unix)]
fn a_read_only_or_linked_database_is_refused() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let install = Install::rows(V091);
    let exported = install.export("a");
    let edits = [
        update(exported.with("ships on zebra days"), "new"),
        delete(exported.with("ships on zebra days")),
        create("four"),
    ];
    let db = install.path.join(DB);
    fs::set_permissions(&db, fs::Permissions::from_mode(0o444)).unwrap();
    for edit in &edits {
        install.refuses("a", edit.clone(), "read-only");
    }
    fs::set_permissions(&db, fs::Permissions::from_mode(0o644)).unwrap();

    let outside = TempDir::new().unwrap();
    let real = outside.path().join("memory");
    let folder = install.path.join("data/memory");
    fs::rename(&folder, &real).unwrap();
    symlink(&real, &folder).unwrap();
    for edit in &edits {
        install.refuses("a", edit.clone(), "symbolic link");
    }
}

/// An edit writes the database that the export read.
#[test]
fn other_places_of_the_database() {
    for place in ["memory/brain.db", "memory.db", "old/brain.db"] {
        let install = Install::rows_at(V082, place);
        // This export does not read a Markdown file, so its sections are no
        // targets.
        install.write("memory/notes.md", "## A\none\n");
        let exported = install.export("a");
        let edit = update(exported.with("ships on zebra days"), "new");
        install.applies("a", edit, place);
        install.applies("a", create("more"), place);
        let after = install.export("a");
        assert_eq!(after.records.len(), exported.records.len() + 1);
        assert!(after.contents().contains(&"new"));
        assert!(!install.path.join(DB).exists());
    }
}

#[test]
fn agents_and_backends_with_no_place_for_the_edit() {
    let install = Install::rows(V091);
    let exported = install.export("a");
    let record = exported.with("ships on zebra days");
    let edits = [update(record, "new"), delete(record), create("four")];

    // ZeroClaw did not add the agent to the database yet.
    let config = format!("{SQLITE}\n[agents.new]\nenabled = true\n");
    install.write("config.toml", &config);
    install.refuses("new", create("four"), "does not know the agent `new`");

    for (config, part) in [
        ("[memory]\nbackend = \"none\"\n", "does not read the memory"),
        (
            "[memory]\nbackend = \"lucid\"\n",
            "does not read the memory",
        ),
        (
            "[agents.a.memory]\nbackend = \"markdown\"\n",
            "its own memory backend `markdown`",
        ),
        (
            "[agents.a.memory]\nbackend = \"none\"\n",
            "its own memory backend `none`",
        ),
    ] {
        install.write("config.toml", config);
        for edit in &edits {
            install.refuses("a", edit.clone(), part);
        }
    }

    // No [memory] section: ZeroClaw uses SQLite.
    install.write("config.toml", "[agents.a.memory]\nbackend = \"sqlite\"\n");
    install.applies("a", edits[0].clone(), DB);

    let empty = Install::new(SQLITE, &[("memory/notes.md", "## A\none\n")]);
    empty.refuses("default", create("four"), "no brain.db yet");
    let broken = Install::rows(V091);
    let binding = broken.binding("a");
    broken.write("config.toml", "[memory");
    let results = ZeroClawAdapter
        .apply_edits(&binding, AGENT, &edits)
        .unwrap();
    for result in results {
        assert!(
            matches!(&result.outcome, Outcome::Failed { reason } if reason.contains("config.toml"))
        );
    }
}

const NOTES: &str = "intro\r\n\r\n## A\r\none\r\n\r\n## B\r\ntwo\r\n";

fn markdown_install() -> Install {
    Install::new(
        MARKDOWN,
        &[
            ("memory/notes.md", NOTES),
            ("memory/whole.md", "a text\nwith no heading\n"),
            ("memory/2026-01-15.md", "## Day\nwork\n"),
            ("memory/session_1.md", "## Turn\nhi\n"),
            ("memory/archive/2026-01-08.md", "## Old day\nwork\n"),
            ("SOUL.md", "# Aria\n\nkind\n"),
            ("IDENTITY.md", "name: Aria"),
            ("AGENTS.md", "rules\n"),
            ("USER.md", "# Sam\n"),
        ],
    )
}

/// Apply one edit that must change `file` to `text` and nothing else.
fn applies_text(install: &Install, edit: Edit, file: &str, text: &str) {
    let before = install.export("default");
    let mut bytes = install.bytes();
    let (key, hash) = install.applies("default", edit.clone(), file);
    assert_eq!(Some(key), edit.target_key);
    bytes.insert(file.to_string(), text.as_bytes().to_vec());
    assert_eq!(install.bytes(), bytes);

    let after = install.export("default");
    if edit.layer != Layer::Memory {
        assert_eq!(before.records, after.records);
        return;
    }
    let mut expected: Vec<String> = before.hashes().into_values().collect();
    let old = expected
        .iter()
        .position(|h| Some(h) == edit.base_hash.as_ref());
    expected.remove(old.unwrap());
    expected.extend(hash);
    expected.sort();
    let mut shown: Vec<String> = after.hashes().into_values().collect();
    shown.sort();
    assert_eq!(shown, expected);
}

#[test]
fn markdown_sections() {
    let install = markdown_install();
    let exported = install.export("default");
    let (notes, whole) = ("memory/notes.md", "memory/whole.md");
    // The IDs come from the first export, as in one list of edits.
    let edit = update(exported.with("## A\none\n"), "## A2\nnew\nlines\n");
    let changed = NOTES.replace("## A\r\none", "## A2\r\nnew\r\nlines");
    applies_text(&install, edit, notes, &changed);
    let edit = update(exported.with("intro\n"), "start");
    let changed = changed.replace("intro", "start");
    applies_text(&install, edit, notes, &changed);
    let edit = delete(exported.with("## B\ntwo"));
    applies_text(
        &install,
        edit,
        notes,
        &changed.replace("## B\r\ntwo\r\n", ""),
    );

    let edit = update(exported.with("a text\nwith no heading"), "short");
    applies_text(&install, edit, whole, "short\n");
    let edit = delete(install.export("default").with("short"));
    applies_text(&install, edit, whole, "");

    let edit = update(exported.with("## B\ntwo"), "## B\nnew");
    install.refuses("default", edit, "does not hold the target");
}

#[test]
fn markdown_refusals() {
    let install = markdown_install();
    let exported = install.export("default");
    for content in ["## Day\nwork", "## Turn\nhi", "## Old day\nwork"] {
        let record = exported.with(content);
        for edit in [update(record, "## New\nx"), delete(record)] {
            install.refuses("default", edit, "episodic");
        }
    }
    let a = exported.with("## A\none\n");
    install.refuses("default", update(a, "no heading"), "level-2 heading");
    install.refuses("default", update(a, "## A\nx\n## B\ny"), "more than one");
    // The agent has no own MEMORY.md, and the export does not read this one.
    install.write("MEMORY.md", "## Old\nx\n");
    install.refuses("default", create("## New\nx"), "MEMORY.md");

    install.write("memory/notes.md", "## A\nagent\n");
    install.refuses(
        "default",
        update(a, "## A\nnew"),
        "does not hold the target",
    );
}

#[test]
fn several_edits_in_one_call() {
    let install = markdown_install();
    let exported = install.export("default");
    let a = exported.with("## A\none\n");
    let outcomes = install.apply(
        "default",
        &[
            update(a, "## A\nfirst"),
            delete(exported.with("## B\ntwo")),
            // The key of the record before the first edit, with a new base.
            Edit {
                base_hash: Some(content_hash("## A\nfirst")),
                ..update(a, "## A\nsecond")
            },
        ],
    );
    for outcome in outcomes {
        assert!(matches!(outcome, Outcome::Applied { .. }), "{outcome:?}");
    }
    let text = install.text("memory/notes.md");
    assert_eq!(text, "intro\r\n\r\n## A\r\nsecond\r\n\r\n");
}

#[test]
fn identity_and_principals() {
    let install = markdown_install();
    let user = alf_core::ids::principal_id(AGENT, "human").to_string();
    for (layer, key, file, base, content, text) in [
        (
            Layer::Identity,
            "soul",
            "SOUL.md",
            "# Aria\n\nkind",
            "calm",
            "calm\n",
        ),
        (
            Layer::Identity,
            "identity_profile",
            "IDENTITY.md",
            "name: Aria",
            "x\n",
            "x",
        ),
        (
            Layer::Identity,
            "operating_instructions",
            "AGENTS.md",
            "rules",
            "## r",
            "## r\n",
        ),
        (
            Layer::Principal,
            &user,
            "USER.md",
            "# Sam",
            "# Kim",
            "# Kim\n",
        ),
    ] {
        applies_text(&install, replace(layer, key, base, content), file, text);
        let edit = replace(layer, key, "another base", content);
        assert!(matches!(
            install.writes_nothing("default", edit),
            Outcome::AlreadyApplied { .. }
        ));
        let edit = replace(layer, key, base, "more");
        let current_hash = content_hash(content);
        assert_eq!(
            install.writes_nothing("default", edit),
            Outcome::NeedsReview { current_hash }
        );
        for operation in [Operation::Create, Operation::Delete] {
            let edit = edit_of(layer, operation, key);
            install.refuses("default", edit, "only an update");
        }
    }
    let after = install.export("default");
    assert_eq!(after.identity["soul"], "calm\n");
    assert_eq!(after.identity["identity_profile"], "x");
    assert_eq!(after.identity["operating_instructions"], "## r\n");
    assert_eq!(after.user.as_deref(), Some("# Kim\n"));

    fs::remove_file(install.path.join("SOUL.md")).unwrap();
    let edit = replace(Layer::Identity, "soul", "calm", "new");
    install.refuses("default", edit, "does not hold the target");
    assert!(!install.path.join("SOUL.md").exists());
}

fn edit_of(layer: Layer, operation: Operation, key: &str) -> Edit {
    edit(layer, operation, Some(key), Some("x"))
}

#[test]
fn an_aieos_identity_is_refused() {
    let json = r#"{"identity": {"names": {"first": "Aria"}}}"#;
    for config in [
        "[identity]\nformat = \"aieos\"\naieos_path = \"identity.json\"\n".to_string(),
        format!("[identity]\nformat = \"aieos\"\naieos_inline = '{json}'\n"),
        "[agents.default.identity]\nformat = \"aieos\"\n".to_string(),
    ] {
        let files = [
            ("identity.json", json),
            ("SOUL.md", "soul"),
            ("USER.md", "u"),
        ];
        let install = Install::new(&config, &files);
        let edit = replace(Layer::Identity, "soul", "soul", "new");
        install.refuses("default", edit, "AIEOS identity: edit it in the AIEOS file");
        // The user profile is not part of the identity.
        let user = alf_core::ids::principal_id(AGENT, "human").to_string();
        let edit = replace(Layer::Principal, &user, "u", "new");
        install.applies("default", edit, "USER.md");
    }
}

/// The export of each agent holds the files of the install folder.
#[test]
fn files_of_several_agents_are_refused() {
    let one = "[agents.main]\nenabled = true\n";
    let install = Install::rows(V091);
    install
        .db()
        .execute_batch(
            "DELETE FROM memories; \
             DELETE FROM agents; INSERT INTO agents VALUES ('d', 'default', '')",
        )
        .unwrap();
    install.write("SOUL.md", "soul");
    install.write("config.toml", &format!("{one}\n[agents.two]\n"));
    let edit = replace(Layer::Identity, "soul", "soul", "new");
    install.refuses("main", edit.clone(), "belongs also to the agent `two`");
    // ZeroClaw adds the agent `default` to each database.
    install.write("config.toml", one);
    install.applies("main", edit, "SOUL.md");
}

#[test]
#[cfg(unix)]
fn linked_and_read_only_files_are_refused() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let install = markdown_install();
    let exported = install.export("default");
    let edits = [
        (
            "memory/notes.md",
            update(exported.with("## A\none\n"), "## A\nnew"),
        ),
        (
            "SOUL.md",
            replace(Layer::Identity, "soul", "# Aria\n\nkind", "new"),
        ),
    ];
    let outside = TempDir::new().unwrap();
    for (n, (name, edit)) in edits.into_iter().enumerate() {
        let file = install.path.join(name);
        fs::set_permissions(&file, fs::Permissions::from_mode(0o444)).unwrap();
        install.refuses("default", edit.clone(), "read-only");
        let real = outside.path().join(n.to_string());
        fs::rename(&file, &real).unwrap();
        symlink(&real, &file).unwrap();
        install.refuses("default", edit, "symbolic link");
    }
}
