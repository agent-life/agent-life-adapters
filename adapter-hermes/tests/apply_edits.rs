//! Approved edits against a live Hermes home (specification Section 6.5).
//!
//! The oracle is the real export: after each edit it must show the
//! `written_hash` of the result at the place of the target, and every other
//! record and every other byte unchanged.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::OnceLock;

use adapter_hermes::HermesAdapter;
use alf_core::reconcile::{reconcile_with_hints, UpdateHint};
use alf_core::{
    compute_delta, content_hash, Adapter, AgentBinding, AlfReader, DeltaOperation, Edit, Layer,
    MemoryRecord, MemoryType, Operation, Outcome,
};
use pretty_assertions::assert_eq;
use tempfile::TempDir;
use uuid::Uuid;
use walkdir::WalkDir;

const AGENT: Uuid = Uuid::from_u128(0xA4);
const MEMORY: &str = "memories/MEMORY.md";
const USER: &str = "memories/USER.md";

const ENTRIES: &str =
    "The lab uses NixOS.\n§\n## Style\n\nTabs, not spaces.\n\n## Tests\n\nAlways \
                       run them.\n§\nAlways run cargo fmt.";

/// The export reads the vault below `HOME`.
fn isolate_home() {
    static TEST_HOME: OnceLock<TempDir> = OnceLock::new();
    TEST_HOME.get_or_init(|| {
        let home = TempDir::new().unwrap();
        std::env::set_var("HOME", home.path());
        std::env::remove_var("ALF_HOME");
        home
    });
}

struct Home {
    _tmp: TempDir,
    path: PathBuf,
    /// The profile that the edits go to.
    profile: String,
}

/// What an export shows: records in file order, and the other targets.
#[derive(Debug)]
struct Exported {
    records: Vec<MemoryRecord>,
    prose: BTreeMap<String, String>,
}

impl Exported {
    fn hashes(&self) -> Vec<String> {
        self.records
            .iter()
            .map(|r| content_hash(&r.content))
            .collect()
    }

    fn index(&self, id: &str) -> usize {
        self.records
            .iter()
            .position(|r| r.id.to_string() == id)
            .unwrap()
    }
}

impl Home {
    fn new(files: &[(&str, &str)]) -> Self {
        isolate_home();
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("home");
        fs::create_dir(&path).unwrap();
        let home = Self {
            _tmp: tmp,
            path,
            profile: "default".to_string(),
        };
        for (name, text) in files {
            home.write(name, text);
        }
        home
    }

    fn with_memory(text: &str) -> Self {
        Self::new(&[(MEMORY, text)])
    }

    /// A home with each kind of target.
    fn standard() -> Self {
        let home = Self::new(&[
            ("SOUL.md", "# Atlas\n\nA steadfast agent.\n"),
            ("config.yaml", "agent:\n  system_prompt: Be terse.\n"),
            (MEMORY, ENTRIES),
            (USER, "**Name:** Ada\n§\nPrefers short answers."),
        ]);
        home.add_session();
        home
    }

    /// A `state.db` with one session.
    fn add_session(&self) {
        rusqlite::Connection::open(self.path.join("state.db"))
            .unwrap()
            .execute_batch(
                "CREATE TABLE schema_version (version INTEGER NOT NULL);
                 INSERT INTO schema_version VALUES (16);
                 CREATE TABLE sessions (id TEXT PRIMARY KEY, source TEXT, started_at REAL);
                 CREATE TABLE messages (id INTEGER PRIMARY KEY, session_id TEXT, role TEXT,
                     content TEXT);
                 INSERT INTO sessions VALUES ('20260101_120000_aa', 'cli', 1767268800.0);
                 INSERT INTO messages VALUES (1, '20260101_120000_aa', 'user', 'hello');",
            )
            .unwrap();
    }

    fn write(&self, name: &str, text: &str) {
        let file = self.path.join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }

    fn text(&self, name: &str) -> String {
        fs::read_to_string(self.path.join(name)).unwrap()
    }

    fn binding(&self) -> AgentBinding {
        let bindings = HermesAdapter.discover_agents(&self.path).unwrap();
        bindings
            .into_iter()
            .find(|b| b.runtime_agent == self.profile)
            .unwrap()
    }

    fn export(&self) -> Exported {
        let out = TempDir::new().unwrap();
        let archive = out.path().join("out.alf");
        HermesAdapter
            .export_agent(&self.binding(), AGENT, &archive)
            .unwrap();
        let mut reader = AlfReader::new(fs::File::open(&archive).unwrap()).unwrap();

        let mut records = reader.read_all_memory().unwrap();
        // The entries in file order, then the sessions.
        records.sort_by_key(|r| {
            let index = r.raw_source_format.as_ref().unwrap()["entry_index"].as_u64();
            index.unwrap_or(u64::MAX)
        });
        let mut prose = BTreeMap::new();
        if let Some(blocks) = reader.read_identity().unwrap().and_then(|i| i.prose) {
            prose.extend(blocks.soul.map(|t| ("soul".to_string(), t)));
            prose.extend(blocks.custom_blocks);
        }
        for p in reader
            .read_principals()
            .unwrap()
            .into_iter()
            .flat_map(|d| d.principals)
        {
            let text = p.profile.prose.unwrap().user_profile.unwrap();
            prose.insert(p.id.to_string(), text);
        }
        Exported { records, prose }
    }

    /// Every file and its bytes, without the agent ID file of the export and
    /// the empty lock files of Hermes.
    fn bytes(&self) -> BTreeMap<String, Vec<u8>> {
        WalkDir::new(&self.path)
            .into_iter()
            .map(Result::unwrap)
            .filter(|e| e.path().is_file() && e.file_name() != ".alf-agent-id")
            .map(|e| {
                let name = e.path().strip_prefix(&self.path).unwrap();
                let name = name.to_str().unwrap().to_string();
                (name, fs::read(e.path()).unwrap())
            })
            .filter(|(name, bytes)| !(name.ends_with(".md.lock") && bytes.is_empty()))
            .collect()
    }

    fn apply(&self, edits: &[Edit]) -> Vec<Outcome> {
        let results = HermesAdapter
            .apply_edits(&self.binding(), AGENT, edits)
            .unwrap();
        assert_eq!(
            results.iter().map(|r| r.edit_id).collect::<Vec<_>>(),
            edits.iter().map(|e| e.id).collect::<Vec<_>>()
        );
        results.into_iter().map(|r| r.outcome).collect()
    }

    /// Apply one edit that must write `file` and nothing else.
    fn apply_one(&self, edit: Edit, file: &str) -> Outcome {
        let before = self.export();
        let mut bytes = self.bytes();
        let outcome = self.apply(std::slice::from_ref(&edit)).remove(0);
        let Outcome::Applied {
            target_key,
            written_hash,
            wrote,
        } = &outcome
        else {
            panic!("not applied: {outcome:?}");
        };
        assert_eq!(wrote, &[self.binding().workspace.join(file)]);

        // Only this file changed, and no temporary file is left.
        let changed = wrote[0].strip_prefix(&self.path).unwrap().to_str().unwrap();
        let mut after_bytes = self.bytes();
        assert_ne!(bytes.remove(changed), after_bytes.remove(changed));
        assert_eq!(bytes, after_bytes);

        // The export shows exactly the written hash at the target.
        let after = self.export();
        if edit.layer == Layer::Memory {
            assert_eq!(before.prose, after.prose);
            let mut expected = before.hashes();
            match edit.operation {
                Operation::Update => {
                    expected[before.index(target_key)] = written_hash.clone().unwrap()
                }
                Operation::Delete => {
                    assert_eq!(written_hash, &None);
                    expected.remove(before.index(target_key));
                }
                Operation::Create => {
                    expected.insert(after.index(target_key), written_hash.clone().unwrap());
                }
            }
            assert_eq!(after.hashes(), expected);
        } else {
            assert_eq!(before.hashes(), after.hashes());
            let mut expected = before.prose;
            expected.insert(target_key.clone(), after.prose[target_key].clone());
            assert_eq!(after.prose, expected);
            assert_eq!(
                Some(content_hash(&after.prose[target_key])),
                written_hash.clone()
            );
        }

        // After a crash before the report, the same create comes again.
        if edit.operation == Operation::Create {
            assert_eq!(
                self.refuse(edit),
                Outcome::AlreadyApplied {
                    target_key: target_key.clone(),
                    written_hash: written_hash.clone(),
                }
            );
        }
        outcome
    }

    /// Apply one edit that must write nothing.
    fn refuse(&self, edit: Edit) -> Outcome {
        let before = self.bytes();
        let outcome = self.apply(&[edit]).remove(0);
        assert_eq!(self.bytes(), before);
        outcome
    }

    fn refuse_reason(&self, edit: Edit) -> String {
        match self.refuse(edit) {
            Outcome::Failed { reason } => reason,
            other => panic!("not failed: {other:?}"),
        }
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
    Edit {
        base_hash: Some(content_hash(&record.content)),
        ..edit(
            Layer::Memory,
            Operation::Update,
            Some(&record.id.to_string()),
            Some(content),
        )
    }
}

fn delete(record: &MemoryRecord) -> Edit {
    Edit {
        base_hash: Some(content_hash(&record.content)),
        ..edit(
            Layer::Memory,
            Operation::Delete,
            Some(&record.id.to_string()),
            None,
        )
    }
}

fn create(content: &str) -> Edit {
    edit(Layer::Memory, Operation::Create, None, Some(content))
}

fn update_prose(layer: Layer, key: &str, base: &str, content: &str) -> Edit {
    Edit {
        base_hash: Some(content_hash(base)),
        ..edit(layer, Operation::Update, Some(key), Some(content))
    }
}

fn user_key() -> String {
    alf_core::ids::principal_id(AGENT, "human").to_string()
}

#[test]
fn entry_update_and_delete() {
    let home = Home::standard();
    for index in 0..3 {
        let record = &home.export().records[index];
        // Several headings are fine: the file has separators.
        let text = format!("## New {index}\n\nx\n\n## More\n\ny");
        home.apply_one(update(record, &text), MEMORY);
    }
    home.apply_one(delete(&home.export().records[1]), MEMORY);

    let home = Home::with_memory("one\n§\ntwo\n");
    home.apply_one(delete(&home.export().records[0]), MEMORY);
    assert_eq!(home.text(MEMORY), "two\n");
    home.apply_one(delete(&home.export().records[0]), MEMORY);
    assert_eq!(home.text(MEMORY), "\n");
    home.apply_one(create("three"), MEMORY);
    assert_eq!(home.export().records.len(), 1);
}

/// All other bytes stay, also separators and white space that Hermes itself
/// would not write.
#[test]
fn other_bytes_stay() {
    let text = "\n one\n\n§\n  two \n§\n\n§\nthree\r\nx\r\n§\r\nfour § 4\n§\nfive\n\n";
    for (index, edited, updated, deleted) in [
        (
            0,
            "1",
            "\n 1\n\n§\n  two \n§\n\n§\nthree\r\nx\r\n§\r\nfour § 4\n§\nfive\n\n",
            "\n two \n§\n\n§\nthree\r\nx\r\n§\r\nfour § 4\n§\nfive\n\n",
        ),
        (
            2,
            "3\n\ny",
            "\n one\n\n§\n  two \n§\n\n§\n3\n\ny\r\n§\r\nfour § 4\n§\nfive\n\n",
            "\n one\n\n§\n  two \n§\n\n§\nfour § 4\n§\nfive\n\n",
        ),
        (
            4,
            "5",
            "\n one\n\n§\n  two \n§\n\n§\nthree\r\nx\r\n§\r\nfour § 4\n§\n5\n\n",
            "\n one\n\n§\n  two \n§\n\n§\nthree\r\nx\r\n§\r\nfour § 4\n\n",
        ),
    ] {
        let home = Home::with_memory(text);
        home.apply_one(update(&home.export().records[index], edited), MEMORY);
        assert_eq!(home.text(MEMORY), updated);

        let home = Home::with_memory(text);
        home.apply_one(delete(&home.export().records[index]), MEMORY);
        assert_eq!(home.text(MEMORY), deleted);
    }

    let home = Home::with_memory(text);
    home.apply_one(create("six"), MEMORY);
    assert_eq!(
        home.text(MEMORY),
        "\n one\n\n§\n  two \n§\n\n§\nthree\r\nx\r\n§\r\nfour § 4\n§\nfive\n§\nsix\n\n"
    );
}

#[test]
fn create_adds_an_entry_at_the_end() {
    let home = Home::standard();
    let Outcome::Applied { written_hash, .. } =
        home.apply_one(create("\n  Never deploy on Friday.\r\nReally.\n"), MEMORY)
    else {
        unreachable!()
    };
    // Hermes keeps no white space around an entry, and reads each line end as a
    // line feed.
    let stored = "Never deploy on Friday.\nReally.";
    assert_eq!(home.text(MEMORY), format!("{ENTRIES}\n§\n{stored}"));
    assert_eq!(written_hash, Some(content_hash(stored)));
    assert_eq!(home.export().records[3].memory_type, MemoryType::Procedural);

    // Several headings in one new entry.
    home.apply_one(create("## Lots\n\na\n\n## Fibers\n\nb"), MEMORY);
    assert_eq!(home.export().records[4].memory_type, MemoryType::Semantic);
}

#[test]
fn create_in_a_missing_or_empty_file() {
    let home = Home::new(&[("SOUL.md", "soul")]);
    home.apply_one(create("one"), MEMORY);
    assert_eq!(home.text(MEMORY), "one");
    home.apply_one(create("two"), MEMORY);
    assert_eq!(home.text(MEMORY), "one\n§\ntwo");

    let home = Home::with_memory("");
    home.apply_one(create("## One\n\ntext"), MEMORY);
    assert_eq!(home.text(MEMORY), "## One\n\ntext");
}

/// Without a separator, the export splits the file at its level-2 headings.
/// Hermes reads one entry.
#[test]
fn a_file_that_splits_at_headings_is_refused() {
    let home = Home::with_memory("## A\n\none § 1\n\n## B\n\ntwo\n");
    let records = home.export().records;
    assert_eq!(records.len(), 2);
    for edit in [update(&records[0], "## A\n\nnew"), delete(&records[1])] {
        let reason = home.refuse_reason(edit);
        assert!(reason.contains("only a part of an entry"), "{reason}");
    }
    // The first separator would make one record of the two.
    let reason = home.refuse_reason(create("three"));
    assert!(reason.contains("level-2 headings"), "{reason}");

    // The agent adds an entry: now the file has a separator.
    home.write(MEMORY, "## A\n\none § 1\n\n## B\n\ntwo\n§\nthree");
    let records = home.export().records;
    assert_eq!(records.len(), 2);
    home.apply_one(create("four"), MEMORY);
    home.apply_one(update(&records[0], "one"), MEMORY);
    assert_eq!(home.text(MEMORY), "one\n§\nthree\n§\nfour");
}

/// The first `MEMORY.md` of a hosted agent. It names the separator in its text.
const HOSTED_SEED: &str = "\
# Memory

§ This is your curated long-term memory. Keep it small and high-signal \u{2014} it is
loaded into your context every session, so distil rather than dump. Add one `§`
entry per durable fact about your human, your work, and lessons learned. Raw
session history is kept separately by Hermes; this file is the distilled
essence. Sync it with `alf sync` (see `ALF.md`) whenever you change it.
";

#[test]
fn the_seed_of_a_hosted_agent_is_one_record() {
    let home = Home::with_memory(HOSTED_SEED);
    let records = home.export().records;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].content, HOSTED_SEED.trim_end());

    home.apply_one(create("A fact."), MEMORY);
    let new = "# Memory\n\nAdd one `§` entry for each fact.";
    home.apply_one(update(&home.export().records[0], new), MEMORY);
    assert_eq!(home.text(MEMORY), format!("{new}\n§\nA fact.\n"));
    home.apply_one(delete(&home.export().records[0]), MEMORY);
    assert_eq!(home.text(MEMORY), "A fact.\n");
}

/// An archive of an alf that split at each U+00A7: its import gives the file
/// back, and the next sync replaces only the records that it split wrongly.
#[test]
fn an_archive_with_the_old_split() {
    let text = format!("{}\n§\nA fact.\n§\nA rule.", HOSTED_SEED.trim_end());
    let home = Home::with_memory(&text);
    let exported = home.export().records;
    let old: Vec<MemoryRecord> = text
        .split('§')
        .map(str::trim)
        .enumerate()
        .map(|(index, entry)| MemoryRecord {
            id: Uuid::new_v5(
                &alf_core::ids::ALF_ID_NAMESPACE,
                format!("hermes-curated:{entry}").as_bytes(),
            ),
            content: entry.to_string(),
            raw_source_format: Some(serde_json::json!({"store": "memory", "entry_index": index})),
            ..exported[0].clone()
        })
        .collect();
    assert_eq!((old.len(), exported.len()), (5, 3));

    let dir = TempDir::new().unwrap();
    let archive = dir.path().join("old.alf");
    HermesAdapter
        .export_agent(&home.binding(), AGENT, &archive)
        .unwrap();
    let bytes = alf_core::replace_memory_records(&fs::read(&archive).unwrap(), &old).unwrap();
    fs::write(&archive, bytes).unwrap();
    let restored = Home::new(&[]);
    HermesAdapter.import(&archive, &restored.path).unwrap();
    assert_eq!(restored.text(MEMORY), text);

    let new = reconcile_with_hints(&old, restored.export().records, &[]).records;
    let delta: Vec<_> = compute_delta(&old, &new)
        .into_iter()
        .map(|entry| (entry.operation, entry.record.id))
        .collect();
    let mut expected = vec![(DeltaOperation::Create, exported[0].id)];
    expected.extend(old[..3].iter().map(|r| (DeltaOperation::Delete, r.id)));
    assert_eq!(delta.len(), expected.len());
    for entry in &expected {
        assert!(delta.contains(entry), "{entry:?}");
    }
    // The next sync after that one sends nothing.
    let again = reconcile_with_hints(&new, restored.export().records, &[]).records;
    assert!(compute_delta(&new, &again).is_empty());
}

#[test]
fn text_that_one_entry_cannot_hold() {
    let home = Home::standard();
    let record = &home.export().records[0];
    for (text, expected) in [
        ("", "the edit has no text"),
        (" \n", "the edit has no text"),
        ("one\n§\ntwo", "U+00A7"),
        ("one\r\n§\r\ntwo", "U+00A7"),
        ("one\n§", "U+00A7"),
        ("§\ntwo", "U+00A7"),
        ("§", "U+00A7"),
    ] {
        for edit in [update(record, text), create(text)] {
            let reason = home.refuse_reason(edit);
            assert!(reason.contains(expected), "{reason}");
        }
    }

    // Inside a line, U+00A7 is text.
    home.apply_one(update(record, "§ 1, see § 4\n§ 2 and §"), MEMORY);
    home.apply_one(create("Read § 5."), MEMORY);
    assert_eq!(home.export().records[3].content, "Read § 5.");

    // The only entry of a file: the export reads one record for each heading.
    let headings = "## A\n\none\n\n## B\n\ntwo";
    let home = Home::with_memory(&format!("one\n§\n{headings}"));
    let record = &home.export().records[0];
    assert!(home.refuse_reason(delete(record)).contains("heading"));
    let home = Home::with_memory("one");
    let record = &home.export().records[0];
    assert!(home
        .refuse_reason(update(record, headings))
        .contains("heading"));
    // A code fence does not change, and the export splits at a heading in it.
    let home = Home::new(&[]);
    let code = "## A\n```\n## code\n```\n\n## B\n\ntwo";
    assert!(home.refuse_reason(create(code)).contains("heading"));
    assert!(!home.path.join("memories").exists());
}

/// The first entry of a file has no separator, so its headings go down.
#[test]
fn create_a_first_entry_with_several_headings() {
    let two = "## A\r\n\r\none\r\n\r\n## B\r\n\r\ntwo\r\n";
    let lowered = "### A\n\none\n\n### B\n\ntwo";
    for home in [Home::new(&[]), Home::with_memory("\n")] {
        home.apply_one(create(two), MEMORY);
        assert_eq!(home.export().records.len(), 1);
        let text = home.text(MEMORY);
        assert!(text.trim_start().starts_with("## Note 20"), "{text}");
        assert!(text.ends_with(&format!("\n{lowered}")), "{text}");

        // The next entry adds a separator, so it keeps its headings.
        let other = "## A\n\none\n\n## B\n\nthree";
        home.apply_one(create(other), MEMORY);
        assert_eq!(home.text(MEMORY), format!("{text}\n§\n{other}"));
        assert!(matches!(
            home.refuse(create(two)),
            Outcome::AlreadyApplied { .. }
        ));
    }

    let home = Home::new(&[]);
    home.apply_one(create("# T\n\n## A\n\none"), MEMORY);
    assert_eq!(home.text(MEMORY), "## T\n\n### A\n\none");

    // The second run on a later day.
    let stored = format!("## Note 2020-01-31\n{lowered}");
    let home = Home::with_memory(&stored);
    let target_key = home.export().records[0].id.to_string();
    let written_hash = Some(content_hash(&stored));
    assert_eq!(
        home.refuse(create(two)),
        Outcome::AlreadyApplied {
            target_key,
            written_hash
        }
    );
    // An entry with no heading gets none, so this is another text.
    let home = Home::with_memory("## Note 2020-01-31\none");
    home.apply_one(create("one"), MEMORY);

    // A file with separators only: nothing splits at a heading.
    let home = Home::with_memory("\n§\n");
    home.apply_one(create("## A\n\none\n\n## B\n\ntwo"), MEMORY);
    assert_eq!(home.text(MEMORY), "\n§\n## A\n\none\n\n## B\n\ntwo");
}

#[test]
fn byte_order_mark_belongs_to_the_first_entry() {
    let home = Home::with_memory("\u{feff}one\n§\ntwo");
    let records = home.export().records;
    assert_eq!(records[0].content, "\u{feff}one");
    home.apply_one(update(&records[1], "2"), MEMORY);
    assert_eq!(home.text(MEMORY), "\u{feff}one\n§\n2");
    home.apply_one(update(&records[0], "1"), MEMORY);
    assert_eq!(home.text(MEMORY), "1\n§\n2");
}

#[test]
fn identity_and_user_profile() {
    let home = Home::standard();
    let user = user_key();
    let new_text = "# New\n\n## A\ntext, see § 4\n§\nmore";
    for (layer, key, file) in [
        (Layer::Identity, "soul", "SOUL.md"),
        (Layer::Principal, user.as_str(), USER),
    ] {
        let base = home.export().prose[key].clone();
        let new = update_prose(layer, key, &base, new_text);
        home.apply_one(new.clone(), file);
        assert!(matches!(home.refuse(new), Outcome::AlreadyApplied { .. }));

        let conflict = home.refuse(update_prose(layer, key, &base, "other"));
        let current_hash = content_hash(new_text);
        assert_eq!(conflict, Outcome::NeedsReview { current_hash });

        assert_eq!(
            home.refuse_reason(update_prose(layer, key, new_text, " ")),
            "the edit has no text"
        );
        for operation in [Operation::Create, Operation::Delete] {
            let reason = home.refuse_reason(edit(layer, operation, Some(key), Some("x")));
            assert!(reason.contains("accept only an update"), "{reason}");
        }

        fs::remove_file(home.path.join(file)).unwrap();
        let reason = home.refuse_reason(update_prose(layer, key, "", "x"));
        assert!(reason.contains("does not hold the target"), "{reason}");
    }
    for key in ["operating_instructions", "identity_profile"] {
        let reason = home.refuse_reason(update_prose(Layer::Identity, key, "", "x"));
        assert!(
            reason.contains("Hermes has no file for this block"),
            "{reason}"
        );
    }
    // A key of one layer is no key of another layer, and a path is no key.
    for (layer, key) in [
        (Layer::Memory, "soul"),
        (Layer::Identity, user.as_str()),
        (Layer::Identity, "system_prompt"),
        (Layer::Principal, "soul"),
        (Layer::Memory, "../out.md"),
        (Layer::Memory, "config.yaml"),
    ] {
        let reason = home.refuse_reason(update_prose(layer, key, "", "x"));
        assert!(reason.contains("does not hold the target"), "{reason}");
    }
}

/// Hermes would refuse each later write of the agent to such a file.
#[test]
fn a_user_profile_that_hermes_cannot_write_back_is_refused() {
    let home = Home::standard();
    let base = home.text(USER);
    let reason = home.refuse_reason(update_prose(
        Layer::Principal,
        &user_key(),
        &base,
        "one\n\n§\n\ntwo",
    ));
    assert!(reason.contains("blank lines"), "{reason}");
}

/// The limits count characters, with the separators between the entries.
#[test]
fn size_limits() {
    // The default: 2,200 characters.
    let home = Home::with_memory("one");
    let reason = home.refuse_reason(create(&"ü".repeat(2195)));
    assert_eq!(
        reason,
        "memories/MEMORY.md would have 2201 characters. \
         The limit of Hermes is 2200 (memory.memory_char_limit)"
    );
    home.apply_one(create(&"ü".repeat(2194)), MEMORY);

    let home = Home::new(&[
        (
            "config.yaml",
            "memory:\n  memory_char_limit: 20\n  user_char_limit: 10\n",
        ),
        (MEMORY, "one\n§\n1234567890"),
        (USER, "0123456789"),
    ]);
    let records = home.export().records;
    home.apply_one(update(&records[0], "1234567"), MEMORY);
    let reason = home.refuse_reason(update(&home.export().records[0], "12345678"));
    assert!(reason.contains("21 characters"), "{reason}");
    let user = user_key();
    let reason = home.refuse_reason(update_prose(
        Layer::Principal,
        &user,
        "0123456789",
        "0123456789a",
    ));
    assert_eq!(
        reason,
        "memories/USER.md would have 11 characters. \
         The limit of Hermes is 10 (memory.user_char_limit)"
    );
    home.apply_one(
        update_prose(Layer::Principal, &user, "0123456789", "012345678\n"),
        USER,
    );
    // `SOUL.md` has no limit.
    home.write("SOUL.md", "soul");
    let soul = "x".repeat(5000);
    home.apply_one(
        update_prose(Layer::Identity, "soul", "soul", &soul),
        "SOUL.md",
    );
}

#[test]
fn a_file_over_the_limit_can_only_become_smaller() {
    let home = Home::new(&[
        (
            "config.yaml",
            "memory:\n  memory_char_limit: 9\n  user_char_limit: 9\n",
        ),
        (MEMORY, "0123456789\n§\nabcdefghij"),
        (USER, "0123456789ab"),
    ]);
    let records = home.export().records;
    for edit in [
        update(&records[0], "9876543210"),
        update(&records[0], "0123456789x"),
        create("x"),
        update_prose(
            Layer::Principal,
            &user_key(),
            "0123456789ab",
            "ba9876543210",
        ),
    ] {
        let reason = home.refuse_reason(edit);
        assert!(reason.contains("The limit of Hermes is 9"), "{reason}");
    }
    home.apply_one(update(&records[0], "012345678"), MEMORY);
    home.apply_one(delete(&records[1]), MEMORY);
    home.apply_one(
        update_prose(Layer::Principal, &user_key(), "0123456789ab", "0123456789a"),
        USER,
    );
}

#[test]
fn conflict_and_gone_targets() {
    let home = Home::standard();
    let record = &home.export().records[0];
    let current_hash = content_hash(&record.content);

    let review = Outcome::NeedsReview {
        current_hash: current_hash.clone(),
    };
    for base in [Some(content_hash("an older text")), None] {
        for mut stale in [update(record, "new"), delete(record)] {
            stale.base_hash = base.clone();
            assert_eq!(home.refuse(stale), review);
        }
    }

    // The store already holds the text, whatever the base is.
    let mut same = update(record, &format!("{}\r\n \n", record.content));
    same.base_hash = Some(content_hash("an older text"));
    let target_key = record.id.to_string();
    assert_eq!(
        home.refuse(same),
        Outcome::AlreadyApplied {
            target_key: target_key.clone(),
            written_hash: Some(current_hash),
        }
    );

    for text in ["the agent changed it", "", " \n"] {
        home.write(MEMORY, text);
        let reason = home.refuse_reason(update(record, "new"));
        assert!(reason.contains("does not hold the target"), "{reason}");
        assert_eq!(
            home.refuse(delete(record)),
            Outcome::AlreadyApplied {
                target_key: target_key.clone(),
                written_hash: None,
            }
        );
    }
}

#[test]
fn sessions_are_refused() {
    let home = Home::standard();
    let exported = home.export();
    let session = exported.records.last().unwrap();
    assert_eq!(session.memory_type, MemoryType::Episodic);
    for edit in [update(session, "new"), delete(session)] {
        let reason = home.refuse_reason(edit);
        assert!(reason.contains("episodic"), "{reason}");
    }
}

/// Edits of one file in one call name the IDs from before the first write.
#[test]
fn several_edits_of_equal_entries() {
    let home = Home::with_memory("one\n§\none\n§\none\n§\ntwo");
    let r = &home.export().records;
    let outcomes = home.apply(&[
        // The other two entries move to the occurrences 0 and 1.
        update(&r[0], "first"),
        delete(&r[1]),
        // This gives `two` the text `one`, after the last `one`.
        update(&r[3], "one"),
        update(&r[2], ""),
        update(&r[2], "third"),
        delete(&r[1]),
        create("new"),
    ]);
    assert_eq!(home.text(MEMORY), "first\n§\nthird\n§\none\n§\nnew");
    let hash = |text| Some(content_hash(text));
    for (outcome, expected) in outcomes.iter().zip([
        Some((&r[0], hash("first"))),
        Some((&r[1], None)),
        Some((&r[3], hash("one"))),
        None,
        Some((&r[2], hash("third"))),
        None,
    ]) {
        match (outcome, expected) {
            (
                Outcome::Applied {
                    target_key,
                    written_hash,
                    ..
                },
                Some((record, hash)),
            ) => assert_eq!((target_key, written_hash), (&record.id.to_string(), &hash)),
            (Outcome::Failed { .. } | Outcome::AlreadyApplied { .. }, None) => {}
            other => panic!("{other:?}"),
        }
    }
    let Outcome::Applied { target_key, .. } = &outcomes[6] else {
        panic!("{:?}", outcomes[6]);
    };
    assert_eq!(home.export().index(target_key), 3);
}

/// Each profile has its own files, its own `config.yaml`, and its own limits.
#[test]
fn profiles() {
    let mut home = Home::standard();
    home.write("config.yaml", "memory:\n  memory_char_limit: 5\n");
    home.write("profiles/coder/SOUL.md", "coder");
    home.write("profiles/coder/memories/MEMORY.md", "one");
    let default = home.export();
    home.profile = "coder".to_string();
    home.apply_one(create("a fact of the coder"), MEMORY);
    home.apply_one(
        update_prose(Layer::Identity, "soul", "coder", "new"),
        "SOUL.md",
    );
    // A record of the other profile is no target.
    let reason = home.refuse_reason(update(&default.records[0], "x"));
    assert!(reason.contains("does not hold the target"), "{reason}");

    home.profile = "default".to_string();
    assert!(home.refuse_reason(create("x")).contains("limit"));
}

/// Hermes holds this lock while it reads and writes the file.
#[test]
fn a_locked_file_defers_the_edit() {
    use fs2::FileExt;

    let home = Home::standard();
    let records = home.export().records;
    let base = home.text(USER);
    let edits = [
        (MEMORY, update(&records[0], "new")),
        (MEMORY, delete(&records[0])),
        (MEMORY, create("new")),
        (
            USER,
            update_prose(Layer::Principal, &user_key(), &base, "new"),
        ),
    ];
    for (file, edit) in &edits {
        let lock = fs::File::create(home.path.join(format!("{file}.lock"))).unwrap();
        lock.lock_exclusive().unwrap();
        let outcome = home.refuse(edit.clone());
        assert!(matches!(outcome, Outcome::Deferred { .. }), "{outcome:?}");
    }
    // The lock ended with the file above, and alf does not keep its own.
    for (file, edit) in [&edits[0], &edits[3]] {
        home.apply_one(edit.clone(), file);
        let lock = fs::File::open(home.path.join(format!("{file}.lock"))).unwrap();
        lock.try_lock_exclusive().unwrap();
    }
}

#[test]
fn a_store_that_the_export_cannot_read_is_refused() {
    let home = Home::standard();
    let record = &home.export().records[0];
    fs::write(home.path.join(MEMORY), b"one\n\xff\n").unwrap();
    for edit in [create("two"), update(record, "new")] {
        let reason = home.refuse_reason(edit);
        assert!(reason.contains(MEMORY), "{reason}");
    }
}

#[test]
#[cfg(unix)]
fn symbolic_links_are_refused() {
    use std::os::unix::fs::symlink;

    let home = Home::standard();
    let exported = home.export();
    let user = user_key();
    let edits = [
        update(&exported.records[0], "new"),
        delete(&exported.records[0]),
        create("new"),
        update_prose(Layer::Principal, &user, &exported.prose[&user], "new"),
        update_prose(Layer::Identity, "soul", &exported.prose["soul"], "new"),
    ];
    let refuse_all = |edits: &[Edit]| {
        for edit in edits {
            let reason = home.refuse_reason(edit.clone());
            assert!(reason.contains("symbolic link"), "{reason}");
        }
    };
    let outside = TempDir::new().unwrap();

    // The lock file is a link: alf makes no file outside the home.
    for file in [MEMORY, USER] {
        let lock = home.path.join(format!("{file}.lock"));
        symlink(outside.path().join("lock"), lock).unwrap();
    }
    refuse_all(&edits[..4]);
    assert!(!outside.path().join("lock").exists());

    // The files are links.
    for (n, name) in [MEMORY, USER, "SOUL.md"].iter().enumerate() {
        let real = outside.path().join(n.to_string());
        fs::rename(home.path.join(name), &real).unwrap();
        symlink(&real, home.path.join(name)).unwrap();
    }
    refuse_all(&edits);

    // A link to a file that does not exist.
    fs::remove_file(home.path.join(MEMORY)).unwrap();
    symlink(outside.path().join("none"), home.path.join(MEMORY)).unwrap();
    refuse_all(&edits[2..3]);
    assert!(!outside.path().join("none").exists());

    // The folder is a link.
    fs::remove_file(home.path.join(MEMORY)).unwrap();
    fs::write(home.path.join(MEMORY), ENTRIES).unwrap();
    let real = outside.path().join("memories");
    fs::rename(home.path.join("memories"), &real).unwrap();
    symlink(&real, home.path.join("memories")).unwrap();
    refuse_all(&edits[..4]);
}

#[test]
#[cfg(unix)]
fn mode_is_kept_and_read_only_is_refused() {
    use std::os::unix::fs::PermissionsExt;

    let home = Home::standard();
    let memory = home.path.join(MEMORY);
    let record = &home.export().records[0];

    fs::set_permissions(&memory, fs::Permissions::from_mode(0o440)).unwrap();
    for edit in [update(record, "new"), delete(record), create("new")] {
        let reason = home.refuse_reason(edit);
        assert!(reason.contains("read-only"), "{reason}");
    }

    fs::set_permissions(&memory, fs::Permissions::from_mode(0o600)).unwrap();
    home.apply_one(update(record, "new"), MEMORY);
    let mode = fs::metadata(&memory).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

/// With the hint of the written hash, the edited record keeps its ID in the
/// archive.
#[test]
fn edited_record_keeps_its_id() {
    let home = Home::standard();
    let before = home.export().records;
    let Outcome::Applied { written_hash, .. } =
        home.apply_one(update(&before[1], "Another text."), MEMORY)
    else {
        unreachable!()
    };
    let hint = UpdateHint {
        id: before[1].id,
        written_hash: written_hash.unwrap(),
    };
    let out = reconcile_with_hints(&before, home.export().records, &[hint]);
    let kept = out.records.iter().find(|r| r.id == before[1].id).unwrap();
    assert_eq!(kept.content, "Another text.");
    assert_eq!((out.stats.created, out.stats.deleted), (0, 0));
}
