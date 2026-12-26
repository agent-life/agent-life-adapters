//! Approved edits through the real binary: `alf sync` and `alf restore` against
//! the mock service, on each runtime.
//!
//! Two oracles tell what happened: an `alf export` of the live store, and the
//! snapshot and deltas that the service holds.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Read};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use alf_core::{content_hash, rebuild_snapshot, AlfReader, MemoryRecord};
use pretty_assertions::assert_eq;
use rusqlite::Connection;
use serde_json::{json, Value};
use tempfile::TempDir;

mod common;
use common::{Curation, MockBackend, MockEdit};

const RUNTIMES: [&str; 4] = ["openclaw", "zeroclaw", "hermes", "generic"];
const ZEROCLAW_SCHEMA: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../adapter-zeroclaw/testkit/captured/brain.db.schema.sql"
));

/// One host with one agent, and its service.
struct Host {
    tmp: TempDir,
    runtime: &'static str,
    agent: String,
    backend: MockBackend,
    edits: std::cell::Cell<u32>,
}

impl Host {
    /// A host that has the records One, Two and Three and has synced once.
    fn new(runtime: &'static str) -> Self {
        let host = Self::unsynced(runtime, &["One", "Two", "Three"]);
        host.sync();
        host.backend.take_requests();
        host
    }

    #[cfg(feature = "fault-injection")]
    fn with_records(runtime: &'static str, names: &[&str]) -> Self {
        let host = Self::unsynced(runtime, names);
        host.sync();
        host
    }

    fn unsynced(runtime: &'static str, names: &[&str]) -> Self {
        let host = Host {
            tmp: TempDir::new().unwrap(),
            runtime,
            agent: String::new(),
            backend: MockBackend::start(),
            edits: Default::default(),
        };
        host.backend.set_curation(Curation::On);
        common::seed_config(&host.home(), &host.backend.url());
        let texts: Vec<String> = names.iter().map(|name| host.text(name, "old")).collect();
        host.write("SOUL.md", "# Atlas\n\nA steady agent.\n");
        match runtime {
            "openclaw" => host.write("MEMORY.md", &(texts.join("\n\n") + "\n")),
            "hermes" => host.write("memories/MEMORY.md", &texts.join("\n\u{a7}\n")),
            "generic" => {
                host.write(
                    ".alf-map.json",
                    &json!({"version": 1, "identity_file": "SOUL.md", "memory_sources": [{
                        "id": "notes", "glob": "NOTES.md", "memory_type": "semantic",
                        "namespace": "notes", "chunking": "by_heading", "create_target": true
                    }]})
                    .to_string(),
                );
                host.write("NOTES.md", &(texts.join("\n\n") + "\n"));
            }
            _ => {
                host.write("config.toml", "[memory]\nbackend = \"sqlite\"\n");
                fs::create_dir_all(host.ws().join("data/memory")).unwrap();
                let db = host.brain_db();
                let ddl: Vec<&str> = ZEROCLAW_SCHEMA
                    .lines()
                    .filter(|line| !line.contains("EXISTS 'memories_fts_"))
                    .collect();
                db.execute_batch(&ddl.join("\n")).unwrap();
                db.execute_batch("INSERT INTO agents VALUES ('id-a', 'atlas', '2026-01-01')")
                    .unwrap();
                for (i, text) in texts.iter().enumerate() {
                    db.execute(
                        "INSERT INTO memories (id, key, content, created_at, updated_at, agent_id) \
                         VALUES (?1, ?1, ?2, ?3, ?3, 'id-a')",
                        rusqlite::params![format!("row-{i}"), text, "2026-01-15T10:00:00+00:00"],
                    )
                    .unwrap();
                }
            }
        }
        let check = host.alf(&["check"], &[]);
        assert!(check.status.success(), "{}", stderr(&check));
        let config = fs::read_to_string(host.home().join(".alf/config.toml")).unwrap();
        let config: toml::Value = toml::from_str(&config).unwrap();
        let agent = config["agents"][0]["alf_agent_id"].as_str().unwrap();
        Host {
            agent: agent.to_string(),
            ..host
        }
    }

    fn home(&self) -> PathBuf {
        self.tmp.path().join("home")
    }

    fn ws(&self) -> PathBuf {
        self.tmp.path().join("ws")
    }

    fn state_file(&self) -> PathBuf {
        let name = format!(".alf/state/{}.edits.json", self.agent);
        self.home().join(name)
    }

    fn state(&self) -> Value {
        serde_json::from_str(&fs::read_to_string(self.state_file()).unwrap()).unwrap()
    }

    fn write(&self, name: &str, text: &str) {
        let file = self.ws().join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.ws().join(name)).unwrap()
    }

    fn brain_db(&self) -> Connection {
        Connection::open(self.ws().join("data/memory/brain.db")).unwrap()
    }

    /// The memory file of a runtime that keeps its records in one.
    fn memory_file(&self) -> &'static str {
        match self.runtime {
            "openclaw" => "MEMORY.md",
            "hermes" => "memories/MEMORY.md",
            _ => "NOTES.md",
        }
    }

    /// The text of a record in the form of the store.
    fn text(&self, name: &str, body: &str) -> String {
        match self.runtime {
            "openclaw" | "generic" => format!("## {name}\n{body}"),
            _ => format!("{name}: {body}"),
        }
    }

    fn command(&self, args: &[&str], env: &[(&str, &str)]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_alf"));
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("ALF_") {
                cmd.env_remove(name);
            }
        }
        cmd.args(args)
            .args(["-r", self.runtime, "-w"])
            .arg(self.ws())
            .env("ALF_HOME", self.home())
            .env("HOME", self.home())
            .envs(env.iter().copied())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    fn alf(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        self.command(args, env).output().unwrap()
    }

    /// A sync that must succeed.
    fn sync(&self) -> Value {
        self.run(&["sync"]).0
    }

    fn run(&self, args: &[&str]) -> (Value, String) {
        let out = self.alf(args, &[]);
        assert!(
            out.status.success(),
            "{} {args:?}: {}{}",
            self.runtime,
            stderr(&out),
            String::from_utf8_lossy(&out.stdout)
        );
        (serde_json::from_slice(&out.stdout).unwrap(), stderr(&out))
    }

    /// The records of the live store.
    fn live(&self) -> Vec<MemoryRecord> {
        let file = self.tmp.path().join("live.alf");
        let out = self.alf(&["export", "-o", file.to_str().unwrap()], &[]);
        assert!(out.status.success(), "{}", stderr(&out));
        records(&fs::read(file).unwrap())
    }

    fn live_texts(&self) -> Vec<String> {
        texts(&self.live())
    }

    /// The archive that a restore would get from the service.
    fn cloud_archive(&self) -> Vec<u8> {
        let (snapshot, deltas) = self.backend.archives(&self.agent);
        let deltas: Vec<&[u8]> = deltas.iter().map(Vec::as_slice).collect();
        rebuild_snapshot(&snapshot, &deltas).unwrap()
    }

    fn cloud(&self) -> Vec<MemoryRecord> {
        records(&self.cloud_archive())
    }

    /// The ID of the record that starts with the name, as the service knows it.
    fn id(&self, name: &str) -> String {
        let start = self.text(name, "");
        let cloud = self.cloud();
        let mut found = cloud.iter().filter(|r| r.content.starts_with(&start));
        let id = found.next().expect(name).id.to_string();
        assert!(found.next().is_none(), "two records {name}");
        id
    }

    fn content(&self, id: &str) -> Option<String> {
        let cloud = self.cloud();
        let record = cloud.iter().find(|r| r.id.to_string() == id)?;
        Some(record.content.trim_end().to_string())
    }

    fn add(&self, mut edit: Value) -> String {
        let number = self.edits.get() + 1;
        self.edits.set(number);
        let id = format!("0193f1c2-5d0e-7a40-9c1e-{number:012}");
        edit["id"] = json!(id);
        for field in [
            "target_key",
            "content",
            "content_hash",
            "base_hash",
            "note_for",
        ] {
            if edit.get(field).is_none() {
                edit[field] = Value::Null;
            }
        }
        if let Some(content) = edit["content"].as_str() {
            edit["content_hash"] = json!(content_hash(content));
        }
        self.backend.add_edit(&self.agent, edit);
        id
    }

    /// Approve an update of a record of the service. Its base is the text there.
    fn update(&self, key: &str, content: &str) -> String {
        let base = content_hash(&self.content(key).unwrap());
        self.add(
            json!({"layer": "memory", "operation": "update", "target_key": key,
            "content": content, "base_hash": base}),
        )
    }

    fn delete(&self, key: &str) -> String {
        let base = content_hash(&self.content(key).unwrap());
        self.add(
            json!({"layer": "memory", "operation": "delete", "target_key": key,
            "base_hash": base}),
        )
    }

    fn create(&self, content: &str) -> String {
        self.add(json!({"layer": "memory", "operation": "create", "content": content}))
    }

    fn note(&self, edit: &str, content: &str) -> String {
        self.add(
            json!({"layer": "memory", "operation": "create", "content": content,
            "note_for": edit}),
        )
    }

    /// The edit with its result in the service.
    fn result(&self, id: &str) -> (String, Value) {
        let edit: MockEdit = self.backend.edit(id);
        (edit.state, edit.result.unwrap_or(Value::Null))
    }

    fn assert_applied(&self, id: &str, sync: Value) -> String {
        let (state, result) = self.result(id);
        assert_eq!(state, "applied", "{}: {result}", self.runtime);
        assert_eq!(result["sync"], sync, "{}: {result}", self.runtime);
        result["target_key"].as_str().unwrap().to_string()
    }

    /// Nothing is left to do: the next sync pushes and reports nothing.
    fn assert_quiet(&self) {
        let deltas = self.backend.delta_count(&self.agent);
        let result = self.sync();
        assert_eq!(result["no_changes"], true, "{}: {result}", self.runtime);
        assert_eq!(
            result["edits"],
            json!({"fetched": 0, "applied": 0, "needs_review": 0, "failed": 0, "deferred": 0,
                "reported": 0, "more": false, "items": []})
        );
        assert_eq!(self.backend.delta_count(&self.agent), deltas);
        assert_eq!(self.state()["results"], json!([]));
        assert_eq!(texts(&self.cloud()), self.live_texts(), "{}", self.runtime);
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn records(archive: &[u8]) -> Vec<MemoryRecord> {
    let mut reader = AlfReader::new(Cursor::new(archive)).unwrap();
    reader.read_all_memory().unwrap()
}

/// The texts of the records, sorted.
fn texts(records: &[MemoryRecord]) -> Vec<String> {
    let mut texts: Vec<_> = records
        .iter()
        .map(|r| r.content.trim_end().to_string())
        .collect();
    texts.sort();
    texts
}

fn sorted(mut texts: Vec<String>) -> Vec<String> {
    texts.sort();
    texts
}

fn delta(sequence: u64) -> Value {
    json!({"kind": "delta", "sequence": sequence,
        "id": format!("00000000-0000-0000-0002-{sequence:012}")})
}

fn snapshot(sequence: u64) -> Value {
    json!({"kind": "snapshot", "sequence": sequence,
        "id": format!("00000000-0000-0000-0001-{sequence:012}")})
}

fn counts(result: &Value) -> BTreeMap<&str, u64> {
    let edits = result["edits"].as_object().unwrap();
    let counts = edits
        .iter()
        .filter_map(|(k, v)| Some((k.as_str(), v.as_u64()?)));
    counts.filter(|(_, n)| *n > 0).collect()
}

// ---------------------------------------------------------------------------
// Each runtime
// ---------------------------------------------------------------------------

#[test]
fn one_sync_applies_an_update_a_create_and_a_delete() {
    for runtime in RUNTIMES {
        let host = Host::new(runtime);
        let (one, two, three) = (host.id("One"), host.id("Two"), host.id("Three"));
        let update = host.update(&one, &host.text("One", "zebra"));
        let create = host.create(&host.text("Four", "walrus"));
        let delete = host.delete(&two);

        let (result, log) = host.run(&["sync"]);
        assert_eq!(
            counts(&result),
            BTreeMap::from([("fetched", 3), ("applied", 3), ("reported", 3)]),
            "{runtime}"
        );
        assert_eq!(result["changes"]["updates"], 1, "{runtime}: {result}");
        assert_eq!(result["changes"]["creates"], 1, "{runtime}: {result}");
        assert_eq!(result["changes"]["deletes"], 1, "{runtime}: {result}");

        // The updated record keeps its ID, and the result names the new record.
        assert_eq!(host.assert_applied(&update, delta(2)), one);
        assert_eq!(host.assert_applied(&delete, delta(2)), two);
        let four = host.assert_applied(&create, delta(2));
        assert_eq!(host.content(&one), Some(host.text("One", "zebra")));
        assert_eq!(host.content(&two), None);
        assert_eq!(host.content(&three), Some(host.text("Three", "old")));
        assert_eq!(host.content(&four), Some(host.text("Four", "walrus")));
        for text in ["zebra", "walrus"] {
            assert!(!log.contains(text), "{runtime}: a text in the log: {log}");
            assert!(!result.to_string().contains(text));
        }
        host.assert_quiet();
    }
}

#[test]
fn a_second_edit_of_the_same_record() {
    for runtime in RUNTIMES {
        let host = Host::new(runtime);
        let one = host.id("One");
        for (n, sequence) in [("second", 2), ("third", 3)] {
            let edit = host.update(&one, &host.text("One", n));
            host.sync();
            assert_eq!(host.assert_applied(&edit, delta(sequence)), one);
            assert_eq!(host.content(&one), Some(host.text("One", n)));
        }

        // The agent changes the record itself, and a person edits the new text.
        if runtime == "zeroclaw" {
            let text = host.text("One", "by the agent");
            host.brain_db()
                .execute(
                    "UPDATE memories SET content = ?1 WHERE id = 'row-0'",
                    [text],
                )
                .unwrap();
        } else {
            let text = host.read(host.memory_file());
            host.write(host.memory_file(), &text.replace("third", "by the agent"));
        }
        host.sync();
        // The Hermes store has no heading, so its record starts a new life here.
        let one = host.id("One");
        let edit = host.update(&one, &host.text("One", "last"));
        host.sync();
        assert_eq!(host.assert_applied(&edit, delta(5)), one);
        let delete = host.delete(&one);
        host.sync();
        assert_eq!(host.assert_applied(&delete, delta(6)), one);
        assert_eq!(host.content(&one), None);
        host.assert_quiet();
    }
}

#[test]
fn a_changed_target_needs_review_and_a_missing_target_fails() {
    for runtime in RUNTIMES {
        let host = Host::new(runtime);
        let one = host.id("One");
        let review = host.update(&one, &host.text("One", "new"));
        let missing = host.add(json!({"layer": "memory", "operation": "update",
            "target_key": "0193a9e0-11aa-7b2c-8d3e-4f5a6b7c8d9e",
            "content": host.text("X", "new"), "base_hash": content_hash("x")}));
        let block = host.add(json!({"layer": "identity", "operation": "update",
            "target_key": "nothing", "content": "x", "base_hash": content_hash("x")}));
        // The base of the edit is an older text.
        let stale = content_hash(&host.text("One", "older"));
        host.backend.set_base_hash(&review, &stale);

        let before = host.live_texts();
        let result = host.sync();
        assert_eq!(
            counts(&result),
            BTreeMap::from([
                ("fetched", 3),
                ("needs_review", 1),
                ("failed", 2),
                ("reported", 3)
            ])
        );
        assert_eq!(result["no_changes"], true, "{runtime}");
        assert_eq!(host.live_texts(), before);

        let (state, sent) = host.result(&review);
        assert_eq!(state, "needs_review");
        let current = content_hash(&host.text("One", "old"));
        assert_eq!(sent["current_hash"], json!(current));
        for id in [missing, block] {
            let (state, sent) = host.result(&id);
            assert_eq!(state, "failed");
            assert!(!sent["reason"].as_str().unwrap().is_empty());
        }
        host.assert_quiet();
    }
}

/// A ZeroClaw agent can delete a memory and save it again under the same key. The
/// new row has another ID.
#[test]
fn a_replaced_zeroclaw_memory_needs_review() {
    let host = Host::new("zeroclaw");
    let update = host.update(&host.id("One"), &host.text("One", "new"));
    let delete = host.delete(&host.id("Two"));
    let gone = host.update(&host.id("Three"), &host.text("Three", "new"));
    host.brain_db()
        .execute_batch(
            "DELETE FROM memories; \
             INSERT INTO memories (id, key, content, created_at, updated_at, agent_id) VALUES \
             ('new-0', 'row-0', 'One: by the agent', '2026-01-16', '2026-01-16', 'id-a'), \
             ('new-1', 'row-1', 'Two: by the agent', '2026-01-16', '2026-01-16', 'id-a')",
        )
        .unwrap();

    host.sync();

    for (edit, name) in [(&update, "One"), (&delete, "Two")] {
        let (state, sent) = host.result(edit);
        assert_eq!(state, "needs_review", "{name}: {sent}");
        // The web app finds the new record by this hash.
        let current = content_hash(&host.text(name, "by the agent"));
        assert_eq!(sent["current_hash"], json!(current));
    }
    assert_eq!(host.result(&gone).0, "failed");
    let texts = ["One: by the agent", "Two: by the agent"];
    assert_eq!(sorted(host.live_texts()), texts);
    assert_eq!(
        sorted(host.cloud().into_iter().map(|r| r.content).collect()),
        texts
    );
    host.assert_quiet();
}

#[test]
fn an_edit_of_the_identity_and_of_the_principal() {
    for runtime in RUNTIMES {
        let host = Host::unsynced(runtime, &["One"]);
        let user = match runtime {
            "hermes" => "memories/USER.md",
            _ => "USER.md",
        };
        host.write(user, "**Name:** Ada\n");
        host.sync();
        let key = match runtime {
            "generic" => "identity_profile",
            _ => "soul",
        };
        let soul = host.add(json!({"layer": "identity", "operation": "update",
            "target_key": key, "content": "# Atlas\n\nNew.",
            "base_hash": content_hash("# Atlas\n\nA steady agent.")}));
        let agent = uuid::Uuid::parse_str(&host.agent).unwrap();
        let principal = alf_core::ids::principal_id(agent, "human").to_string();
        let profile = host.add(json!({"layer": "principal", "operation": "update",
            "target_key": principal, "content": "**Name:** Ada L.",
            "base_hash": content_hash("**Name:** Ada")}));

        host.sync();
        assert_eq!(host.assert_applied(&soul, delta(2)), key);
        assert_eq!(host.read("SOUL.md"), "# Atlas\n\nNew.\n");
        if runtime == "generic" {
            assert_eq!(host.result(&profile).0, "failed");
        } else {
            assert_eq!(host.assert_applied(&profile, delta(2)), principal);
            assert_eq!(host.read(user), "**Name:** Ada L.\n");
        }
        host.assert_quiet();
    }
}

// ---------------------------------------------------------------------------
// Crash points
// ---------------------------------------------------------------------------

/// Stop the sync at each point, then sync again: each result comes once, no edit
/// is written twice, and the service gets the change once.
#[cfg(feature = "fault-injection")]
#[test]
fn each_crash_point() {
    // The point, whether the next sync needs `--recover`, and the sync that the
    // result names.
    let points: [((&str, &str), bool, Value); 7] = [
        (("ALF_EDITS_FAULT", "after_fetch"), false, delta(2)),
        (("ALF_EDITS_FAULT", "after_write"), false, delta(2)),
        (("ALF_WATCH_FAULT_BEFORE_UPLOAD", "1"), false, delta(2)),
        // The service has the change, and nothing on the host says so.
        (("ALF_WATCH_FAULT_AFTER_UPLOAD", "1"), true, Value::Null),
        (("ALF_EDITS_FAULT", "after_settle"), true, delta(2)),
        (("ALF_EDITS_FAULT", "before_report"), false, delta(2)),
        (("ALF_EDITS_FAULT", "after_report"), false, delta(2)),
    ];
    for runtime in RUNTIMES {
        for (point, recover, sync) in points.clone() {
            let what = format!("{runtime} {point:?}");
            let host = Host::new(runtime);
            let (one, two) = (host.id("One"), host.id("Two"));
            // A new heading, so that only the hint can find the record again.
            let update = host.update(&one, &host.text("Uno", "new"));
            let create = host.create(&host.text("Four", "created"));
            let delete = host.delete(&two);

            let out = host.alf(&["sync"], &[point]);
            assert_eq!(out.status.code(), Some(137), "{what}: {}", stderr(&out));
            if recover {
                let out = host.alf(&["sync"], &[]);
                assert_eq!(out.status.code(), Some(1), "{what}");
                assert!(stderr(&out).contains("Sequence conflict") || !out.stdout.is_empty());
                host.run(&["sync", "--recover"]);
            } else {
                host.sync();
            }

            assert_eq!(host.assert_applied(&update, sync.clone()), one, "{what}");
            assert_eq!(host.assert_applied(&delete, sync.clone()), two, "{what}");
            let four = host.assert_applied(&create, sync);
            assert_eq!(host.content(&one), Some(host.text("Uno", "new")), "{what}");
            assert_eq!(
                host.content(&four),
                Some(host.text("Four", "created")),
                "{what}"
            );
            let expected = vec![
                host.text("Uno", "new"),
                host.text("Four", "created"),
                host.text("Three", "old"),
            ];
            assert_eq!(host.live_texts(), sorted(expected), "{what}");
            assert_eq!(host.backend.delta_count(&host.agent), 1, "{what}");
            host.assert_quiet();
        }
    }
}

/// Two records have the same text. A crash after the write must not make the next
/// sync write into the other one.
#[cfg(feature = "fault-injection")]
#[test]
fn a_crash_with_equal_texts() {
    for runtime in RUNTIMES {
        for delete in [true, false] {
            for index in [0, 1] {
                let what = format!("{runtime} delete={delete} index={index}");
                let host = Host::with_records(runtime, &["Same", "Same", "Three"]);
                let same = host.text("Same", "old");
                let cloud = host.cloud();
                let equal: Vec<_> = cloud
                    .iter()
                    .filter(|r| r.content.trim_end() == same)
                    .collect();
                assert_eq!(equal.len(), 2, "{what}");
                let (target, other) = (equal[index].id, equal[1 - index].id);
                let edit = match delete {
                    true => host.delete(&target.to_string()),
                    false => host.update(&target.to_string(), &host.text("Other", "new")),
                };
                let out = host.alf(&["sync"], &[("ALF_EDITS_FAULT", "after_write")]);
                assert_eq!(out.status.code(), Some(137), "{what}");
                let written = host.live_texts();
                host.sync();
                assert_eq!(host.live_texts(), written, "{what}");
                assert_eq!(host.assert_applied(&edit, delta(2)), target.to_string());
                assert_eq!(host.content(&other.to_string()), Some(same), "{what}");
                host.assert_quiet();
            }
        }
    }
}

/// The host stops after the push, and nobody knows the result. A person then
/// replaces the edit, on top of the text that the push brought.
#[cfg(feature = "fault-injection")]
#[test]
fn a_new_edit_of_a_target_with_an_open_outcome() {
    for runtime in RUNTIMES {
        let host = Host::new(runtime);
        let one = host.id("One");
        let first = host.update(&one, &host.text("Uno", "first"));
        host.alf(&["sync"], &[("ALF_WATCH_FAULT_AFTER_UPLOAD", "1")]);
        host.backend.cancel_edit(&first);
        let second = host.update(&one, &host.text("Eins", "second"));
        host.run(&["sync", "--recover"]);
        let (state, sent) = host.result(&first);
        assert_eq!(
            (state.as_str(), &sent["status"]),
            ("canceled", &json!("applied"))
        );
        assert_eq!(sent["sync"], Value::Null, "{runtime}");
        assert_eq!(host.assert_applied(&second, delta(3)), one, "{runtime}");
        assert_eq!(host.content(&one), Some(host.text("Eins", "second")));
        host.assert_quiet();
    }
}

// ---------------------------------------------------------------------------
// Several edits that touch each other
// ---------------------------------------------------------------------------

#[test]
fn an_update_to_the_text_of_another_record() {
    for runtime in RUNTIMES {
        // The new text equals the text of Two. The target must change, and the IDs
        // stay apart.
        let host = Host::new(runtime);
        let (one, two) = (host.id("One"), host.id("Two"));
        let edit = host.update(&one, &host.text("Two", "old"));
        host.sync();
        assert_eq!(host.assert_applied(&edit, delta(2)), one);
        assert_eq!(
            host.content(&one),
            Some(host.text("Two", "old")),
            "{runtime}"
        );
        assert_eq!(
            host.content(&two),
            Some(host.text("Two", "old")),
            "{runtime}"
        );
        host.assert_quiet();
    }
}

#[test]
fn an_update_to_the_text_of_a_deleted_record() {
    for runtime in RUNTIMES {
        let host = Host::new(runtime);
        let (one, two) = (host.id("One"), host.id("Two"));
        let delete = host.delete(&two);
        let edit = host.update(&one, &host.text("Two", "old"));
        host.sync();
        assert_eq!(host.assert_applied(&edit, delta(2)), one, "{runtime}");
        assert_eq!(host.assert_applied(&delete, delta(2)), two);
        assert_eq!(
            host.content(&one),
            Some(host.text("Two", "old")),
            "{runtime}"
        );
        assert_eq!(host.content(&two), None, "{runtime}");
        host.assert_quiet();
    }
}

/// One gets the text of Two, and Two gets a new one.
#[test]
fn an_update_to_the_text_that_another_edit_replaces() {
    for runtime in RUNTIMES {
        let host = Host::new(runtime);
        let (one, two) = (host.id("One"), host.id("Two"));
        let first = host.update(&one, &host.text("Two", "old"));
        let second = host.update(&two, &host.text("Dos", "new"));
        host.sync();
        assert_eq!(host.assert_applied(&first, delta(2)), one, "{runtime}");
        assert_eq!(host.assert_applied(&second, delta(2)), two, "{runtime}");
        assert_eq!(host.content(&one), Some(host.text("Two", "old")));
        assert_eq!(host.content(&two), Some(host.text("Dos", "new")));
        host.assert_quiet();
    }
}

/// The agent wrote the new text itself, into another record that is not synced.
#[test]
fn an_update_to_the_text_of_a_record_that_the_agent_added() {
    for runtime in ["openclaw", "hermes", "generic"] {
        let host = Host::new(runtime);
        let one = host.id("One");
        let new = host.text("Uno", "new");
        let separator = if runtime == "hermes" {
            "\n\u{a7}\n"
        } else {
            "\n"
        };
        let text = host.read(host.memory_file());
        host.write(host.memory_file(), &format!("{text}{separator}{new}"));
        let edit = host.update(&one, &new);
        host.sync();
        assert_eq!(host.assert_applied(&edit, delta(2)), one, "{runtime}");
        assert!(!host.live_texts().contains(&host.text("One", "old")));
        assert_eq!(host.live_texts().len(), 4, "{runtime}");
        host.assert_quiet();
    }
}

/// The agent changes the record between the write and the sync. Another record
/// holds the text of the edit, and it must keep its ID.
#[test]
fn a_changed_record_does_not_take_the_id_of_an_equal_text() {
    let host = Host::new("openclaw");
    let (one, two) = (host.id("One"), host.id("Two"));
    let edit = host.update(&one, "## Two\nold");
    host.run(&["restore", "--agent", &host.agent]);
    let text = host.read("MEMORY.md");
    host.write(
        "MEMORY.md",
        &text.replacen("## Two\nold", "## Agent\ntext", 1),
    );
    host.sync();
    assert_eq!(host.result(&edit).0, "failed");
    assert_eq!(host.content(&two), Some("## Two\nold".into()));
    assert_eq!(host.live_texts().len(), 3);
    host.assert_quiet();
}

#[test]
fn a_create_and_then_an_update_to_the_same_text() {
    for runtime in RUNTIMES {
        // The update gives the ID of the new record to the updated one.
        let host = Host::new(runtime);
        let one = host.id("One");
        let text = host.text("Four", "both");
        let create = host.create(&text);
        let update = host.update(&one, &text);
        host.sync();
        assert_eq!(host.assert_applied(&update, delta(2)), one, "{runtime}");
        let four = host.assert_applied(&create, delta(2));
        assert!(four != one, "{runtime}");
        assert_eq!(host.content(&four), Some(text), "{runtime}");
        host.assert_quiet();
    }
}

#[test]
fn a_new_record_under_the_heading_of_a_deleted_one() {
    for runtime in RUNTIMES {
        let host = Host::new(runtime);
        let two = host.id("Two");
        let delete = host.delete(&two);
        let create = host.create(&host.text("Two", "again"));
        host.sync();
        assert_eq!(host.assert_applied(&delete, delta(2)), two, "{runtime}");
        let new = host.assert_applied(&create, delta(2));
        assert!(new != two, "{runtime}");
        assert_eq!(host.content(&two), None, "{runtime}");
        assert_eq!(host.content(&new), Some(host.text("Two", "again")));
        host.assert_quiet();
    }
}

#[test]
fn a_create_of_a_text_that_exists() {
    for runtime in RUNTIMES {
        let host = Host::new(runtime);
        let one = host.id("One");
        let create = host.create(&host.text("One", "old"));
        let result = host.sync();
        assert_eq!(result["no_changes"], true);
        assert_eq!(host.assert_applied(&create, Value::Null), one, "{runtime}");
        host.assert_quiet();

        // Another edit makes the sync push. That sync did not carry this record.
        let exists = host.create(&host.text("Two", "old"));
        let new = host.create(&host.text("Four", "new"));
        host.sync();
        host.assert_applied(&exists, Value::Null);
        host.assert_applied(&new, delta(2));
        host.assert_quiet();
    }
}

// ---------------------------------------------------------------------------
// Correction notes
// ---------------------------------------------------------------------------

#[test]
fn a_note_follows_its_edit() {
    for runtime in RUNTIMES {
        let host = Host::new(runtime);
        let (one, two) = (host.id("One"), host.id("Two"));
        let update = host.update(&one, &host.text("One", "new"));
        let note = host.note(&update, &host.text("Note", "for one"));
        let review = host.update(&two, &host.text("Two", "new"));
        host.backend.set_base_hash(&review, &content_hash("older"));
        let skipped = host.note(&review, &host.text("Note", "for two"));

        let result = host.sync();
        assert_eq!(
            counts(&result),
            BTreeMap::from([
                ("fetched", 4),
                ("applied", 2),
                ("needs_review", 1),
                ("reported", 3)
            ])
        );
        host.assert_applied(&update, delta(2));
        let id = host.assert_applied(&note, delta(2));
        assert_eq!(host.content(&id), Some(host.text("Note", "for one")));
        assert_eq!(host.result(&review).0, "needs_review");
        assert_eq!(host.result(&skipped), ("canceled".into(), Value::Null));
        host.assert_quiet();
        assert!(!host.live_texts().contains(&host.text("Note", "for two")));

        // The service already has the edit of this note as applied.
        let alone = host.note(&update, &host.text("Note", "alone"));
        host.sync();
        host.assert_applied(&alone, delta(3));
        host.assert_quiet();
    }
}

/// A crash between the edit and its note.
#[test]
fn a_note_of_an_edit_that_the_state_file_holds() {
    let host = Host::new("openclaw");
    let one = host.id("One");
    let update = host.update(&one, &host.text("One", "new"));
    // The push fails, so the outcome of the edit stays on the host.
    host.backend.bump_sequence(&host.agent);
    assert!(!host.alf(&["sync"], &[]).status.success());
    assert_eq!(host.state()["results"][0]["edit_id"], json!(update));

    host.backend.unbump_sequence(&host.agent);
    let note = host.note(&update, &host.text("Note", "late"));
    host.run(&["sync", "--recover"]);
    host.assert_applied(&update, delta(2));
    host.assert_applied(&note, delta(2));
    host.assert_quiet();
}

// ---------------------------------------------------------------------------
// Services
// ---------------------------------------------------------------------------

#[test]
fn a_service_without_curation() {
    for (curation, silent) in [
        (Curation::UnknownRoute, true),
        (Curation::Gateway, true),
        (Curation::NoAgent, false),
        (Curation::Broken, false),
        (Curation::NoJson, false),
        (Curation::NoAnswer, false),
    ] {
        let host = Host::new("openclaw");
        host.backend.set_curation(curation);
        let text = host.read("MEMORY.md");
        host.write("MEMORY.md", &text.replace("old", "changed"));
        let (result, log) = host.run(&["sync"]);
        assert_eq!(result["delta"], true, "{curation:?}");
        assert!(result.get("edits").is_none(), "{curation:?}: {result}");
        assert_eq!(
            log.contains("Could not get"),
            !silent,
            "{curation:?}: {log}"
        );
        assert!(!host.state_file().exists(), "{curation:?}");

        // With nothing to push, too.
        let (result, _) = host.run(&["sync"]);
        assert_eq!(result["no_changes"], true, "{curation:?}");
    }
}

#[test]
fn a_sync_with_no_edit_sends_one_request_and_exports_once() {
    let host = Host::new("openclaw");
    let path = format!("GET /agents/{}/edits/pending", host.agent);
    let (_, log) = host.run(&["sync"]);
    assert_eq!(host.backend.take_requests(), std::slice::from_ref(&path));
    assert_eq!(log.matches("xporting").count(), 1, "{log}");
    assert!(!log.contains("Applying"), "{log}");

    // A first sync asks for nothing.
    let host = Host::unsynced("openclaw", &["One"]);
    host.create("## New\ntext");
    let result = host.sync();
    assert!(result.get("edits").is_none());
    assert!(!host.backend.take_requests().contains(&path));
}

#[test]
fn an_edit_that_this_version_does_not_know_waits() {
    let host = Host::new("openclaw");
    let one = host.id("One");
    let layer = host.add(json!({"layer": "skill", "operation": "update", "content": "secret"}));
    let operation = host.add(json!({"layer": "memory", "operation": "merge"}));
    let content = host.add(json!({"layer": {"secret": 1}, "operation": "update"}));
    let note = host.note(&operation, "## Note\nfor an unknown edit");
    let update = host.update(&one, "## One\nnew");

    let (result, log) = host.run(&["sync"]);
    assert_eq!(
        counts(&result),
        BTreeMap::from([
            ("fetched", 5),
            ("applied", 1),
            ("deferred", 4),
            ("reported", 1)
        ])
    );
    assert!(!log.contains("secret"), "{log}");
    host.assert_applied(&update, delta(2));
    for id in [layer, operation, content, note] {
        assert_eq!(host.result(&id), ("approved".into(), Value::Null));
    }
}

#[test]
fn the_next_sync_gets_the_edits_that_did_not_fit() {
    let host = Host::new("openclaw");
    host.backend.set_page(1);
    let first = host.create("## Four\none");
    let second = host.create("## Five\ntwo");
    let result = host.sync();
    assert_eq!(result["edits"]["more"], true);
    host.assert_applied(&first, delta(2));
    let result = host.sync();
    assert_eq!(result["edits"]["more"], false);
    host.assert_applied(&second, delta(3));
}

#[test]
fn the_results_wait_until_the_service_takes_them() {
    let host = Host::new("openclaw");
    let create = host.create("## Four\nnew");
    let failed = host.add(json!({"layer": "memory", "operation": "create", "content": " "}));
    host.backend.fail_results(true);
    let (result, log) = host.run(&["sync"]);
    assert_eq!(result["edits"]["applied"], 1);
    assert_eq!(result["edits"]["reported"], 0);
    assert!(log.contains("Could not report"), "{log}");
    let status = status_json(&host);
    assert_eq!(status["agents"][0]["edits"]["unreported_results"], 2);
    assert!(status["agents"][0]["edits"]["last_checked_at"].is_string());

    // The edits are still approved, and the host does not write them again.
    let before = host.live_texts();
    host.sync();
    assert_eq!(host.live_texts(), before);
    assert_eq!(host.backend.delta_count(&host.agent), 1);
    // A person cancels one of them. Its result still goes to the service.
    host.backend.cancel_edit(&create);
    host.backend.fail_results(false);
    let result = host.sync();
    assert_eq!(counts(&result), BTreeMap::from([("reported", 2)]));
    let (state, sent) = host.result(&create);
    assert_eq!((state.as_str(), &sent["sync"]), ("canceled", &delta(2)));
    assert_eq!(host.result(&failed).0, "failed");
    host.assert_quiet();
}

fn status_json(host: &Host) -> Value {
    // `help` takes no runtime and no workspace.
    let out = Command::new(env!("CARGO_BIN_EXE_alf"))
        .args(["help", "status"])
        .env("ALF_HOME", host.home())
        .output()
        .unwrap();
    serde_json::from_slice(&out.stdout).unwrap()
}

// ---------------------------------------------------------------------------
// Sync modes
// ---------------------------------------------------------------------------

#[test]
fn a_snapshot_carries_the_edits() {
    let host = Host::new("openclaw");
    host.write("notes.txt", "tracked");
    host.run(&["add", "notes.txt"]);
    let one = host.id("One");
    let edit = host.update(&one, "## Uno\nnew");
    let result = host.sync();
    assert_eq!(result["delta"], false);
    assert_eq!(host.assert_applied(&edit, snapshot(2)), one);
    assert_eq!(host.content(&one), Some("## Uno\nnew".into()));
    host.assert_quiet();
}

#[test]
fn recover_applies_after_the_base_is_back() {
    for runtime in RUNTIMES {
        let host = Host::new(runtime);
        let one = host.id("One");
        // The record has another ID in a new read of the store.
        host.update(&one, &host.text("Uno", "second"));
        host.sync();
        let base = format!(".alf/state/{}-snapshot.alf", host.agent);
        fs::remove_file(host.home().join(base)).unwrap();
        let edit = host.update(&one, &host.text("Eins", "third"));
        assert!(!host.alf(&["sync"], &[]).status.success());
        assert!(!host.backend.edit(&edit).fetched, "no base, no edit");

        let (result, _) = host.run(&["sync", "--recover"]);
        assert_eq!(result["recovered"], true);
        assert_eq!(host.assert_applied(&edit, delta(3)), one, "{runtime}");
        assert_eq!(host.content(&one), Some(host.text("Eins", "third")));
        host.assert_quiet();
    }
}

/// Another host pushed first. The way out is a restore, which undoes the edit in
/// the workspace, so the host must write it again.
#[test]
fn a_conflict_and_then_a_restore() {
    for runtime in RUNTIMES {
        let host = Host::new(runtime);
        let one = host.id("One");
        let edit = host.update(&one, &host.text("Uno", "new"));
        let review = host.update(&host.id("Two"), &host.text("Two", "new"));
        host.backend.set_base_hash(&review, &content_hash("older"));
        host.backend.bump_sequence(&host.agent);
        let out = host.alf(&["sync"], &[]);
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(host.state()["results"].as_array().unwrap().len(), 2);
        assert_eq!(host.result(&edit).1, Value::Null);

        // The same conflict again: the edit is not written a second time.
        let before = host.live_texts();
        assert!(!host.alf(&["sync"], &[]).status.success());
        assert_eq!(host.live_texts(), before);
        // That sync could report the edit that needs review.
        assert_eq!(host.result(&review).0, "needs_review");

        let (restored, _) = host.run(&["restore", "--agent", &host.agent]);
        let warnings = restored["warnings"].to_string();
        assert!(warnings.contains("1 approved edit(s)"), "{warnings}");
        assert!(
            host.live_texts().contains(&host.text("Uno", "new")),
            "{runtime}"
        );
        assert_eq!(
            host.result(&edit).1,
            Value::Null,
            "the restore reports nothing"
        );
        // The mock moved its sequence without a delta, so the restore is behind it.
        host.backend.unbump_sequence(&host.agent);
        host.sync();
        assert_eq!(host.assert_applied(&edit, delta(2)), one, "{runtime}");
        host.assert_quiet();
    }
}

/// A person replaces an edit after the host wrote it and before the push.
#[test]
fn an_edit_that_was_canceled_after_the_write() {
    for runtime in RUNTIMES {
        let host = Host::new(runtime);
        let one = host.id("One");
        let first = host.update(&one, &host.text("Uno", "first"));
        host.backend.bump_sequence(&host.agent);
        assert!(!host.alf(&["sync"], &[]).status.success());
        host.backend.unbump_sequence(&host.agent);

        host.backend.cancel_edit(&first);
        // The page still showed the text from before the first edit.
        let second = host.update(&one, &host.text("Eins", "second"));
        host.sync();
        let (state, sent) = host.result(&first);
        assert_eq!(
            (state.as_str(), &sent["sync"]),
            ("canceled", &delta(2)),
            "{runtime}"
        );
        let (state, sent) = host.result(&second);
        assert_eq!(state, "needs_review", "{runtime}: {sent}");
        assert_eq!(
            sent["current_hash"],
            json!(content_hash(&host.text("Uno", "first")))
        );
        assert_eq!(host.content(&one), Some(host.text("Uno", "first")));
        host.assert_quiet();
    }
}

#[test]
fn a_head_restore_applies_and_a_preview_does_not() {
    for runtime in RUNTIMES {
        let host = Host::new(runtime);
        let one = host.id("One");
        let edit = host.update(&one, &host.text("Uno", "new"));
        let note = host.note(&edit, &host.text("Note", "why"));

        host.run(&["restore", "--agent", &host.agent, "--at-sequence", "1"]);
        host.run(&["restore", "--agent", &host.agent, "--dry-run"]);
        assert!(!host.backend.edit(&edit).fetched);

        // A new host: the restore finds no store.
        let old = host.tmp.path().join("old");
        fs::rename(host.ws(), &old).unwrap();
        fs::create_dir(host.ws()).unwrap();
        if runtime == "zeroclaw" {
            fs::copy(old.join("config.toml"), host.ws().join("config.toml")).unwrap();
        }
        host.run(&["restore", "--agent", &host.agent]);
        let texts = sorted(vec![
            host.text("Uno", "new"),
            host.text("Two", "old"),
            host.text("Three", "old"),
            host.text("Note", "why"),
        ]);
        assert_eq!(host.live_texts(), texts, "{runtime}");
        assert_eq!(host.backend.delta_count(&host.agent), 0);
        assert_eq!(host.result(&edit).1, Value::Null);
        // A second restore changes nothing.
        host.run(&["restore", "--agent", &host.agent]);
        assert_eq!(host.live_texts(), texts, "{runtime}");

        let result = host.sync();
        assert_eq!(result["edits"]["applied"], 2, "{result}");
        assert_eq!(host.assert_applied(&edit, delta(2)), one, "{runtime}");
        host.assert_applied(&note, delta(2));
        host.assert_quiet();
    }
}

/// `alf restore` with only an ID: a new machine has no mapping of the agent.
#[test]
fn a_head_restore_on_a_new_machine() {
    for runtime in RUNTIMES {
        let host = Host::new(runtime);
        let edit = host.update(&host.id("One"), &host.text("One", "new"));
        fs::remove_dir_all(host.home()).unwrap();
        fs::remove_dir_all(host.ws()).unwrap();
        common::seed_config(&host.home(), &host.backend.url());
        host.run(&["restore", "--agent", &host.agent]);
        assert!(
            host.live_texts().contains(&host.text("One", "new")),
            "{runtime}"
        );
        host.sync();
        host.assert_applied(&edit, delta(2));
        host.assert_quiet();
    }
}

// ---------------------------------------------------------------------------
// The agent at work
// ---------------------------------------------------------------------------

#[test]
fn a_busy_store_defers_the_edit() {
    let host = Host::new("zeroclaw");
    let edit = host.update(&host.id("One"), "One: new");
    let note = host.note(&edit, "Note: why");
    let db = host.brain_db();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    let result = host.sync();
    assert_eq!(
        counts(&result),
        BTreeMap::from([("fetched", 2), ("deferred", 2)])
    );
    assert_eq!(result["no_changes"], true);
    assert_eq!(host.state()["results"], json!([]));
    db.execute_batch("ROLLBACK").unwrap();
    host.sync();
    host.assert_applied(&edit, delta(2));
    host.assert_applied(&note, delta(2));
}

/// The agent replaces the text between a restore and the next sync.
#[test]
fn the_export_must_show_the_edit() {
    let host = Host::new("openclaw");
    let edit = host.update(&host.id("One"), "## One\nnew");
    host.run(&["restore", "--agent", &host.agent]);
    let text = host.read("MEMORY.md");
    host.write("MEMORY.md", &text.replace("new", "by the agent"));
    let result = host.sync();
    assert_eq!(
        counts(&result),
        BTreeMap::from([("fetched", 1), ("failed", 1), ("reported", 1)])
    );
    let (state, sent) = host.result(&edit);
    assert_eq!(state, "failed");
    assert_eq!(sent["reason"], "the export does not show the edit");
    host.assert_quiet();
}

#[test]
fn two_syncs_at_the_same_time() {
    let host = Host::new("openclaw");
    let edits: Vec<String> = (0..5)
        .map(|n| host.create(&format!("## New {n}\ntext")))
        .collect();
    let mut running: Vec<_> = (0..3)
        .map(|_| host.command(&["sync"], &[]).spawn().unwrap())
        .collect();
    for child in &mut running {
        assert!(child.wait().unwrap().success());
    }
    for edit in edits {
        host.assert_applied(&edit, delta(2));
    }
    assert_eq!(host.live_texts().len(), 8);
    host.assert_quiet();
}

#[test]
fn sync_all_goes_on_after_an_agent_that_fails() {
    let host = Host::new("openclaw");
    let edit = host.update(&host.id("One"), "## One\nnew");
    // A second agent whose ID file names another agent.
    let other = host.tmp.path().join("other");
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("SOUL.md"), "# B").unwrap();
    fs::write(
        other.join(".alf-agent-id"),
        uuid::Uuid::from_u128(7).to_string(),
    )
    .unwrap();
    let config = host.home().join(".alf/config.toml");
    let mut text = fs::read_to_string(&config).unwrap();
    let first = text.find("[[agents]]").unwrap();
    text.insert_str(
        first,
        &format!(
            "[[agents]]\nruntime = \"openclaw\"\nruntime_agent = \"b\"\nalf_agent_id = \"{}\"\n\
             workspace = {:?}\nenabled = true\n\n",
            uuid::Uuid::from_u128(8),
            other
        ),
    );
    fs::write(&config, text).unwrap();

    let out = host.alf(&["sync", "--all"], &[]);
    assert_eq!(out.status.code(), Some(1));
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    let rows = result["results"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{result}");
    assert_eq!(rows[0]["ok"], false);
    assert!(rows[0].get("edits").is_none());
    assert_eq!(rows[1]["edits"]["applied"], 1, "{result}");
    host.assert_applied(&edit, delta(2));
}

// ---------------------------------------------------------------------------
// State file and output
// ---------------------------------------------------------------------------

#[test]
fn a_broken_state_file_loses_nothing() {
    let host = Host::new("openclaw");
    let edit = host.update(&host.id("One"), "## Uno\nnew");
    host.backend.bump_sequence(&host.agent);
    assert!(!host.alf(&["sync"], &[]).status.success());
    host.backend.unbump_sequence(&host.agent);
    fs::write(host.state_file(), "{\"results\": [{\"edit").unwrap();
    let (_, log) = host.run(&["sync", "--recover"]);
    assert!(log.contains("Starting without the edit results"), "{log}");
    host.assert_applied(&edit, delta(2));
    host.assert_quiet();
}

#[test]
fn the_state_file_is_private_and_holds_no_text() {
    let host = Host::new("openclaw");
    host.create("## Four\nvery secret words");
    host.backend.fail_results(true);
    host.sync();
    let text = fs::read_to_string(host.state_file()).unwrap();
    assert!(!text.contains("secret"), "{text}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(host.state_file())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

/// Without a place for the outcomes, the store stays unchanged.
#[cfg(unix)]
#[test]
fn no_write_without_the_state_file() {
    let host = Host::new("openclaw");
    let edit = host.create("## Four\nnew");
    fs::create_dir(host.state_file()).unwrap();
    let before = host.read("MEMORY.md");
    let result = host.sync();
    assert_eq!(
        counts(&result),
        BTreeMap::from([("fetched", 1), ("deferred", 1)])
    );
    assert_eq!(host.read("MEMORY.md"), before);
    fs::remove_dir(host.state_file()).unwrap();
    host.sync();
    host.assert_applied(&edit, delta(2));
}

#[test]
fn the_human_output_names_the_edits() {
    let host = Host::new("openclaw");
    let (one, two) = (host.id("One"), host.id("Two"));
    host.update(&one, "## One\nnew");
    let review = host.update(&two, "## Two\nnew");
    host.backend.set_base_hash(&review, &content_hash("older"));
    let out = host.alf(&["--human", "sync"], &[]);
    let text = String::from_utf8(out.stdout).unwrap();
    let line = "Approved edits: 1 applied, 1 need review, 0 failed, 0 deferred (2 reported)";
    assert!(text.contains(line), "{text}");
    let line = format!("{review}: the target changed after the edit was made");
    assert!(text.contains(&line), "{text}");
    let out = host.alf(&["--human", "sync"], &[]);
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(!text.contains("Approved edits"), "{text}");
}

// ---------------------------------------------------------------------------
// The watch loop of `alf mcp serve`
// ---------------------------------------------------------------------------

/// The fastest loop: it looks for changes each 100 ms, and asks and syncs each second.
const FAST_LOOP: [(&str, &str); 4] = [
    ("ALF_WATCH_TICK_MS", "100"),
    ("ALF_WATCH_QUIESCE_MS", "100"),
    ("ALF_WATCH_DELTA_FLOOR_MS", "1000"),
    ("ALF_WATCH_DEFAULT_INTERVAL_MS", "1000"),
];

/// A running `alf mcp serve`.
struct Server<'a> {
    host: &'a Host,
    child: Child,
    log: Arc<Mutex<String>>,
}

impl<'a> Server<'a> {
    fn start(host: &'a Host) -> Self {
        let mut command = host.command(&["mcp", "serve"], &FAST_LOOP);
        let mut child = command.stdin(Stdio::piped()).spawn().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let log = Arc::new(Mutex::new(String::new()));
        let copy = log.clone();
        thread::spawn(move || {
            let mut buffer = [0; 4096];
            while let Ok(n @ 1..) = stderr.read(&mut buffer) {
                let text = String::from_utf8_lossy(&buffer[..n]);
                copy.lock().unwrap().push_str(&text);
            }
        });
        Self { host, child, log }
    }

    /// Start the server and wait for its catch-up sync.
    fn ready(host: &'a Host) -> Self {
        let server = Self::start(host);
        server.wait("the catch-up sync", |s| s.syncs() == 1);
        host.backend.take_requests();
        server
    }

    fn log(&self) -> String {
        self.log.lock().unwrap().clone()
    }

    fn syncs(&self) -> usize {
        self.log().matches("watch sync ok").count()
    }

    fn wait(&self, what: &str, done: impl Fn(&Self) -> bool) {
        let end = Instant::now() + Duration::from_secs(60);
        while !done(self) {
            let runtime = self.host.runtime;
            assert!(Instant::now() < end, "{runtime}: {what}\n{}", self.log());
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Wait until the loop asked for edits three more times. In this time it also
    /// had the chance for each other sync.
    fn wait_for_checks(&self) {
        self.host.backend.take_requests();
        let asked = std::cell::Cell::new(0);
        self.wait("three requests for edits", |s| {
            let requests = s.host.backend.take_requests();
            asked.set(asked.get() + requests.iter().filter(|r| is_check(r)).count());
            asked.get() >= 3
        });
    }

    fn wait_for_result(&self, edit: &str) {
        self.wait("the result of the edit", |s| {
            s.host.backend.edit(edit).result.is_some()
        });
    }

    /// The number of syncs since the start, when no other sync follows.
    fn assert_syncs(&self, expected: usize) {
        self.wait_for_checks();
        let runtime = self.host.runtime;
        assert_eq!(self.syncs(), expected, "{runtime}\n{}", self.log());
        assert!(!self.log().contains("parked"), "{}", self.log());
    }
}

impl Drop for Server<'_> {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn is_check(request: &str) -> bool {
    request.starts_with("GET ") && request.ends_with("/edits/pending")
}

/// Run the test for each host at the same time.
fn side_by_side(hosts: Vec<Host>, test: fn(&Host)) {
    thread::scope(|scope| {
        for host in hosts {
            scope.spawn(move || test(&host));
        }
    });
}

/// ZeroClaw keeps its database in this mode.
fn use_a_log(host: &Host) {
    let mode: String = host
        .brain_db()
        .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
}

#[test]
fn the_loop_applies_an_edit_with_one_sync() {
    let mut hosts: Vec<Host> = RUNTIMES.map(Host::new).into();
    let host = Host::unsynced("zeroclaw", &["One", "Two", "Three"]);
    use_a_log(&host);
    host.sync();
    hosts.push(host);
    side_by_side(hosts, |host| {
        let (one, two) = (host.id("One"), host.id("Two"));
        let server = Server::ready(host);
        server.assert_syncs(1);

        let update = host.update(&one, &host.text("One", "new"));
        server.wait_for_result(&update);
        assert_eq!(host.assert_applied(&update, delta(2)), one);
        assert_eq!(host.content(&one), Some(host.text("One", "new")));
        server.assert_syncs(2);
        assert_eq!(host.backend.delta_count(&host.agent), 1);

        // The agent writes the same file after the edit.
        if host.runtime == "zeroclaw" {
            host.brain_db()
                .execute("DELETE FROM memories WHERE id = 'row-1'", [])
                .unwrap();
        } else {
            let text = host.read(host.memory_file());
            let changed = text.replace(&host.text("Two", "old"), &host.text("Two", "by the agent"));
            assert_ne!(text, changed);
            host.write(host.memory_file(), &changed);
        }
        server.wait("the change of the agent", |s| s.syncs() == 3);
        server.assert_syncs(3);
        assert_ne!(host.content(&two), Some(host.text("Two", "old")));
        drop(server);
        host.assert_quiet();
    });
}

/// The agent has its database open, so the edit goes into the log file.
#[test]
fn the_loop_applies_an_edit_to_an_open_database() {
    let host = Host::unsynced("zeroclaw", &["One", "Two"]);
    use_a_log(&host);
    let agent = host.brain_db();
    let change = |id: &str| {
        let sql = "UPDATE memories SET content = 'by the agent' WHERE id = ?1";
        assert_eq!(agent.execute(sql, [id]).unwrap(), 1);
    };
    change("row-1");
    host.sync();
    let one = host.id("One");
    let server = Server::ready(&host);
    let update = host.update(&one, "One: new");
    server.wait_for_result(&update);
    server.assert_syncs(2);
    assert!(host.ws().join("data/memory/brain.db-wal").exists());
    change("row-0");
    server.wait("the change of the agent", |s| s.syncs() == 3);
    server.assert_syncs(3);
    assert_eq!(host.content(&one), Some("by the agent".into()));
}

/// In both modes, SQLite makes and removes files next to the database.
#[test]
fn the_loop_applies_an_edit_to_a_mapped_database() {
    for mode in ["DELETE", "WAL"] {
        let host = Host::unsynced("generic", &["One"]);
        let db = Connection::open(host.ws().join("facts.db")).unwrap();
        db.pragma_update(None, "journal_mode", mode).unwrap();
        db.execute_batch(
            "CREATE TABLE facts (id TEXT PRIMARY KEY, body TEXT);
             INSERT INTO facts VALUES ('a', 'Fact: old'), ('b', 'Other: old')",
        )
        .unwrap();
        drop(db);
        host.write(
            ".alf-map.json",
            &json!({"version": 1, "memory_sources": [{
                "id": "facts", "glob": "facts.db", "memory_type": "semantic", "namespace": "facts",
                "chunking": "sqlite_rows",
                "sqlite": {"table": "facts", "id_column": "id", "content_column": "body"}
            }]})
            .to_string(),
        );
        host.sync();
        let cloud = host.cloud();
        let fact = cloud.iter().find(|r| r.content == "Fact: old").unwrap();
        let server = Server::ready(&host);
        let update = host.update(&fact.id.to_string(), "Fact: new");
        server.wait_for_result(&update);
        let syncs = server.log().matches("Syncing").count();
        server.assert_syncs(syncs);
        assert_eq!(host.result(&update).0, "applied", "{mode}");
        assert_eq!(host.content(&fact.id.to_string()), Some("Fact: new".into()));
    }
}

#[test]
fn the_loop_applies_an_edit_of_the_files_of_an_agent() {
    let host = Host::unsynced("zeroclaw", &["One"]);
    host.write(
        "config.toml",
        "[memory]\nbackend = \"sqlite\"\n\n[agents.atlas]\nenabled = true\n",
    );
    host.write("agents/atlas/workspace/SOUL.md", "# Atlas\n\nOld.\n");
    host.sync();
    let server = Server::ready(&host);
    let edit = host.add(
        json!({"layer": "identity", "operation": "update", "target_key": "soul",
        "content": "# Atlas\n\nNew.", "base_hash": content_hash("# Atlas\n\nOld.")}),
    );
    server.wait_for_result(&edit);
    host.assert_applied(&edit, delta(2));
    let soul = "agents/atlas/workspace/SOUL.md";
    assert!(host.read(soul).contains("New."));
    server.assert_syncs(2);
    host.write(soul, "# Atlas\n\nBy the agent.\n");
    server.wait("the change of the agent", |s| s.syncs() == 3);
    server.assert_syncs(3);
}

/// The first sync of the server asks for the edits too.
#[test]
fn the_catch_up_sync_applies_an_edit() {
    let host = Host::new("openclaw");
    let edit = host.update(&host.id("One"), "## One\nnew");
    let server = Server::ready(&host);
    host.assert_applied(&edit, delta(2));
    server.assert_syncs(1);
}

/// No edit, no curation, or an error: no sync, and the loop asks again.
#[test]
fn an_answer_without_edits_starts_no_sync() {
    let host = Host::new("openclaw");
    let one = host.id("One");
    let server = Server::ready(&host);
    let checked = || host.state()["last_checked_at"].as_str().map(str::to_string);
    let before = checked();
    server.assert_syncs(1);
    assert_ne!(checked(), before, "the status shows the last check");
    for curation in [Curation::UnknownRoute, Curation::Gateway] {
        host.backend.set_curation(curation);
        server.assert_syncs(1);
    }
    assert!(!server.log().contains("could not ask"), "{}", server.log());
    for curation in [Curation::Broken, Curation::NoJson, Curation::NoAgent] {
        host.backend.set_curation(curation);
        server.assert_syncs(1);
        assert!(server.log().contains("could not ask for approved edits"));
    }
    host.backend.set_curation(Curation::On);
    let edit = host.update(&one, "## One\nnew");
    server.wait_for_result(&edit);
    server.assert_syncs(2);
}

#[test]
fn the_loop_gets_the_edits_that_did_not_fit() {
    let host = Host::new("openclaw");
    host.backend.set_page(1);
    let (one, two) = (host.id("One"), host.id("Two"));
    let first = host.update(&one, "## One\nnew");
    let second = host.update(&two, "## Two\nnew");
    let server = Server::ready(&host);
    server.wait_for_result(&second);
    host.assert_applied(&first, delta(2));
    host.assert_applied(&second, delta(3));
    server.assert_syncs(2);
}

/// A service that does not answer holds up neither the loop nor the stop. The
/// limit of the request is 30 seconds.
#[test]
fn a_silent_service_stops_nothing() {
    let host = Host::new("openclaw");
    let silent = || {
        host.backend.set_curation(Curation::On);
        let server = Server::ready(&host);
        host.backend.set_curation(Curation::Silent);
        host.backend.take_requests();
        server.wait("a request", |s| {
            s.host.backend.take_requests().iter().any(|r| is_check(r))
        });
        (server, Instant::now())
    };
    let limit = Duration::from_secs(20);

    let (server, start) = silent();
    host.write("MEMORY.md", "## One\nby the agent\n");
    server.wait("the sync of the change", |s| {
        s.log().matches("Syncing").count() == 2
    });
    assert!(start.elapsed() < limit);
    drop(server);

    let (mut server, start) = silent();
    drop(server.child.stdin.take());
    server.child.wait().unwrap();
    assert!(start.elapsed() < limit, "{:?}", start.elapsed());
}
