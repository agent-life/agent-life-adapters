//! `alf sync` of a ZeroClaw install, against a mock service: private memories
//! stay on the host and the output says how many, and the files in the folder of
//! the agent do not cause an upload when they did not change.

use std::fs;
use std::io::{Cursor, Read};
use std::path::PathBuf;

use alf_core::manifest::DeltaOperation;
use alf_core::DeltaReader;
use assert_cmd::cargo::cargo_bin_cmd;
use rusqlite::Connection;
use serde_json::Value;
use tempfile::TempDir;

mod common;

const SCHEMA: &str =
    include_str!("../../adapter-zeroclaw/testkit/captured/brain.db.schema-0.9.1.sql");

struct Host {
    home: TempDir,
    backend: common::MockBackend,
    agent_id: String,
}

impl Host {
    /// An install with one agent, a shared memory, and a memory that is not
    /// private yet.
    fn new() -> Self {
        let home = TempDir::new().unwrap();
        let backend = common::MockBackend::start();
        common::seed_config(home.path(), &backend.url());
        let host = Self {
            home,
            backend,
            agent_id: String::new(),
        };
        fs::create_dir_all(host.path("data/memory")).unwrap();
        // ZeroClaw makes the folder when the agent first runs.
        fs::create_dir_all(host.path("agents/main/workspace")).unwrap();
        fs::write(host.path("config.toml"), "[agents.main]\nenabled = true\n").unwrap();
        // SQLite makes the shadow tables of the full-text index itself.
        let ddl: Vec<&str> = SCHEMA
            .lines()
            .filter(|line| !line.contains("EXISTS 'memories_fts_"))
            .collect();
        let db = host.db();
        db.execute_batch(&ddl.join("\n")).unwrap();
        db.execute_batch(
            "INSERT INTO agents VALUES ('id-a', 'main', '2026-01-01'); \
             INSERT INTO memories (id, key, content, created_at, updated_at, agent_id) VALUES \
             ('00000000-0000-0000-0000-000000000001', 'deploy', 'ships on zebra days', \
              '2026-01-15T10:00:00Z', '2026-01-15T10:00:00Z', 'id-a'), \
             ('00000000-0000-0000-0000-000000000002', 'quokka-key', 'the quokka diagnosis', \
              '2026-01-15T10:00:00Z', '2026-01-15T10:00:00Z', 'id-a')",
        )
        .unwrap();
        host
    }

    fn path(&self, name: &str) -> PathBuf {
        self.home.path().join(".zeroclaw").join(name)
    }

    fn db(&self) -> Connection {
        Connection::open(self.path("data/memory/brain.db")).unwrap()
    }

    fn text(&self, args: &[&str]) -> String {
        let mut command = cargo_bin_cmd!("alf");
        command
            .env("HOME", self.home.path())
            .env("ALF_HOME", self.home.path())
            .env_remove("ALF_AGENT")
            .env_remove("ALF_HUMAN")
            .current_dir(self.home.path())
            .args(args);
        let output = command.assert().success().get_output().stdout.clone();
        String::from_utf8(output).unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.text(args)).unwrap()
    }

    fn sync(&mut self) -> Value {
        let result = self.json(&["sync", "-r", "zeroclaw"]);
        self.agent_id = result["agent"]["alf_agent_id"]
            .as_str()
            .unwrap()
            .to_string();
        result
    }

    fn delta(&self, sequence: u64) -> Vec<u8> {
        let url = format!(
            "{}/blob/{}/delta/{sequence}",
            self.backend.url(),
            self.agent_id
        );
        let response = reqwest::blocking::get(url).unwrap();
        response.error_for_status().unwrap().bytes().unwrap().into()
    }
}

fn holds(delta: &[u8], word: &str) -> bool {
    let mut reader = DeltaReader::new(Cursor::new(delta)).unwrap();
    let mut names = vec!["memory/delta.jsonl".to_string()];
    names.extend(
        reader
            .manifest()
            .changes
            .raw
            .iter()
            .flat_map(|raw| raw.changed.clone()),
    );
    names.iter().any(|name| {
        let bytes = reader.read_raw_entry(name).unwrap();
        bytes.windows(word.len()).any(|w| w == word.as_bytes())
    })
}

#[test]
fn private_memories_stay_on_the_host() {
    let mut host = Host::new();
    let first = host.sync();
    assert_eq!(first["private_memories_left_out"], 0);

    // An older alf uploaded a private memory. The first sync of this version
    // deletes it in the service, and does not send its text again.
    let private = "UPDATE memories SET principal_id = 'user:wombat' WHERE key = 'quokka-key'";
    host.db().execute(private, []).unwrap();
    let second = host.sync();
    assert_eq!(second["private_memories_left_out"], 1);
    assert_eq!(second["delta"], true);
    assert_eq!(second["changes"]["deletes"], 1);
    let delta = host.delta(second["sequence"].as_u64().unwrap());
    let entries = DeltaReader::new(Cursor::new(&delta))
        .unwrap()
        .read_memory_deltas()
        .unwrap()
        .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].operation, DeltaOperation::Delete);
    assert_eq!(
        entries[0].record.id.to_string(),
        "00000000-0000-0000-0000-000000000002"
    );
    assert_eq!(entries[0].record.content, "(deleted)");
    for word in ["quokka", "wombat"] {
        assert!(!holds(&delta, word), "{word}");
    }

    let third = host.sync();
    assert_eq!(third["no_changes"], true);
    assert_eq!(third["private_memories_left_out"], 1);
    let all = host.json(&["sync", "-r", "zeroclaw", "--all"]);
    assert_eq!(all["results"][0]["private_memories_left_out"], 1);
    let export = host.json(&["export", "-r", "zeroclaw", "-o", "out.alf"]);
    assert_eq!(export["private_memories_left_out"], 1);
    let preview = host.json(&["export", "-r", "zeroclaw", "--dry-run"]);
    assert_eq!(preview["private_memories_left_out"], 1);
    for args in [
        &["--human", "sync", "-r", "zeroclaw"][..],
        &["--human", "sync", "-r", "zeroclaw", "--all"],
        &["--human", "export", "-r", "zeroclaw", "-o", "out.alf"],
        &["--human", "export", "-r", "zeroclaw", "--dry-run"],
    ] {
        let text = host.text(args);
        assert!(text.contains("Private memories left out: 1 "), "{text}");
        assert!(!text.contains("quokka"), "{text}");
    }

    // A restore of the snapshot and its delta.
    host.db()
        .execute("DELETE FROM memories WHERE key = 'deploy'", [])
        .unwrap();
    host.json(&["restore", "-r", "zeroclaw"]);
    let db = host.db();
    let mut statement = db
        .prepare("SELECT content, principal_id FROM memories ORDER BY id")
        .unwrap();
    let rows: Vec<(String, Option<String>)> = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        rows,
        [
            ("ships on zebra days".to_string(), None),
            (
                "the quokka diagnosis".to_string(),
                Some("user:wombat".to_string())
            )
        ]
    );
    assert_eq!(host.sync()["no_changes"], true);
}

/// The files exist before the update of alf, so they are new only to the backup.
#[test]
fn files_that_are_new_to_the_backup_go_up_once() {
    let mut host = Host::new();
    host.sync();
    let folder = host.path("agents/main/workspace");
    for name in ["SOUL.md", "USER.md", "MEMORY.md"] {
        fs::write(folder.join(name), format!("## {name}\ntext\n")).unwrap();
    }
    let second = host.sync();
    // A delta, not a new snapshot.
    assert_eq!(second["delta"], true);
    assert_eq!(second["changes"]["creates"], 1);
    assert_eq!(second["changes"]["identity"], true);
    for _ in 0..2 {
        // The same bytes with a new time.
        fs::write(folder.join("MEMORY.md"), "## MEMORY.md\ntext\n").unwrap();
        assert_eq!(host.sync()["no_changes"], true);
    }

    fs::write(folder.join("SOUL.md"), "template").unwrap();
    host.json(&["restore", "-r", "zeroclaw"]);
    let mut soul = String::new();
    let mut file = fs::File::open(folder.join("SOUL.md")).unwrap();
    file.read_to_string(&mut soul).unwrap();
    assert_eq!(soul, "## SOUL.md\ntext\n");
}

#[test]
fn an_agent_that_never_ran_syncs() {
    let mut host = Host::new();
    fs::remove_dir(host.path("agents/main/workspace")).unwrap();
    let result = host.sync();
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(result["delta"], false, "a first snapshot: {result}");
    assert_eq!(host.sync()["no_changes"], true);
}
