//! ZeroClaw 0.9.1 keeps the private memory of one person in rows of `brain.db`
//! with a `principal_id`. These rows stay on the host: no part of an archive
//! holds their text, and a restore does not change them.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use adapter_zeroclaw::ZeroClawAdapter;
use alf_core::include::{IncludeList, INCLUDE_FILE};
use alf_core::{Adapter, AgentBinding, AlfReader, ExportReport, ImportOptions, RestoreMode};
use pretty_assertions::assert_eq;
use rusqlite::types::Value;
use rusqlite::Connection;
use tempfile::TempDir;
use uuid::Uuid;

mod common;
use common::{make_brain_db, V082, V091};

const AGENT: Uuid = Uuid::from_u128(0xA9);
const DB: &str = "data/memory/brain.db";
/// A layout in which the raw copy of `memory/` reaches the database.
const DB_IN_MEMORY: &str = "memory/brain.db";

/// Two private rows of `a`, one of `b`, and one of `a` that ZeroClaw deleted:
/// its text can stay in a free page. `quokka` is in each text and each key.
const PRIVATE_ROWS: &str = "\
    INSERT INTO memories (id, key, content, created_at, updated_at, agent_id, principal_id) VALUES \
    ('00000000-0000-0000-0000-0000000000f1', 'p|11:user:wombat7:default-|quokka-1', \
     'the quokka diagnosis', '2026-01-16', '2026-01-16', 'id-a', 'user:wombat'), \
    ('00000000-0000-0000-0000-0000000000f2', 'p|0:7:default-|quokka-2', \
     'the quokka salary', '2026-01-16', '2026-01-16', 'id-a', ''), \
    ('00000000-0000-0000-0000-0000000000f3', 'p|11:user:wombat7:default-|quokka-3', \
     'the quokka address', '2026-01-16', '2026-01-16', 'id-b', 'user:wombat'), \
    ('00000000-0000-0000-0000-0000000000f4', 'p|11:user:wombat7:default-|quokka-4', \
     'the quokka secret', '2026-01-16', '2026-01-16', 'id-a', 'user:wombat'); \
    DELETE FROM memories WHERE id = '00000000-0000-0000-0000-0000000000f4';";

fn install(tmp: &TempDir, database: &str, schema: &str) -> (PathBuf, Connection) {
    common::isolate_home();
    let path = tmp.path().join("zeroclaw");
    fs::create_dir(&path).unwrap();
    fs::write(path.join("config.toml"), "schema_version = 4\n").unwrap();
    let db = make_brain_db(&path.join(database), schema);
    (path, db)
}

fn binding(install: &Path, alias: &str) -> AgentBinding {
    let agents = ZeroClawAdapter.discover_agents(install).unwrap();
    agents
        .into_iter()
        .find(|binding| binding.runtime_agent == alias)
        .unwrap()
}

fn export(install: &Path, alias: &str, archive: &Path) -> ExportReport {
    ZeroClawAdapter
        .export_agent(&binding(install, alias), AGENT, archive)
        .unwrap()
}

fn restore(archive: &Path, workspace: &Path, mode: RestoreMode) -> Vec<String> {
    let options = ImportOptions {
        mode,
        ..Default::default()
    };
    ZeroClawAdapter
        .import_with_options(archive, workspace, options)
        .unwrap()
        .warnings
}

/// The names of the entries of an archive that hold `word`, in any case.
fn entries_with(archive: &Path, word: &str) -> Vec<String> {
    let mut zip = zip::ZipArchive::new(fs::File::open(archive).unwrap()).unwrap();
    let mut found = Vec::new();
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index).unwrap();
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes).unwrap();
        let bytes = bytes.to_ascii_lowercase();
        if bytes.windows(word.len()).any(|w| w == word.as_bytes()) {
            found.push(entry.name().to_string());
        }
    }
    found
}

fn names(archive: &Path) -> Vec<String> {
    AlfReader::new(fs::File::open(archive).unwrap())
        .unwrap()
        .file_names()
}

fn contents(archive: &Path) -> Vec<String> {
    let mut reader = AlfReader::new(fs::File::open(archive).unwrap()).unwrap();
    let records = reader.read_all_memory().unwrap();
    records.into_iter().map(|r| r.content).collect()
}

fn rows(db: &Connection, condition: &str) -> Vec<Vec<Value>> {
    // The index has to agree with the table.
    db.execute_batch("INSERT INTO memories_fts(memories_fts) VALUES ('integrity-check')")
        .unwrap();
    let mut statement = db
        .prepare(&format!(
            "SELECT rowid, * FROM memories WHERE {condition} ORDER BY id"
        ))
        .unwrap();
    let columns = statement.column_count();
    let rows = statement
        .query_map([], |row| (0..columns).map(|i| row.get(i)).collect())
        .unwrap();
    rows.map(Result::unwrap).collect()
}

#[test]
fn no_part_of_the_archive_holds_a_private_row() {
    for (database, open) in [(DB, true), (DB_IN_MEMORY, true), (DB_IN_MEMORY, false)] {
        let tmp = TempDir::new().unwrap();
        let (install, db) = install(&tmp, database, V091);
        db.execute_batch(PRIVATE_ROWS).unwrap();
        // A copy of the database, and tracked files.
        let folder = install.join(database).parent().unwrap().to_path_buf();
        db.execute("VACUUM INTO ?1", [folder.join("copy").to_str().unwrap()])
            .unwrap();
        fs::write(folder.join("notes.md"), "a note\n").unwrap();
        let mut list = IncludeList::default();
        for name in ["", "-wal", "-shm"] {
            list.add(&format!("{database}{name}"));
        }
        list.save(&install).unwrap();
        // With no open connection there is no WAL file.
        let _open = open.then_some(db);

        for (alias, shared, private) in [("a", "shared of a", 2), ("b", "shared of b", 1)] {
            let archive = tmp.path().join("out.alf");
            let report = export(&install, alias, &archive);
            assert_eq!(report.private_memories_left_out, private);
            let workspace = binding(&install, alias).workspace;
            let preview = ZeroClawAdapter.enumerate_workspace(&workspace).unwrap();
            assert_eq!(preview.private_memories_left_out, private);
            let shown = |w: &String| preview.warnings.contains(w);
            assert!(report.warnings.iter().all(shown));
            for word in ["quokka", "wombat", "diagnosis", "salary", "secret"] {
                assert_eq!(entries_with(&archive, word), [""; 0], "{word} {database}");
            }
            assert_eq!(contents(&archive), [shared]);
            assert!(names(&archive).contains(&format!("raw/zeroclaw/{INCLUDE_FILE}")));
            let left_out = format!("raw/zeroclaw/{database}");
            assert!(!names(&archive).iter().any(|n| n.starts_with(&left_out)));
            assert!(report.warnings.iter().any(|w| w.starts_with(database)));
        }
    }
}

/// A database with no private rows by its schema: the backup is as before.
#[test]
fn an_older_database_stays_in_the_raw_copy() {
    let tmp = TempDir::new().unwrap();
    let (install, _open) = install(&tmp, DB_IN_MEMORY, V082);
    let archive = tmp.path().join("out.alf");
    let report = export(&install, "a", &archive);
    assert_eq!(contents(&archive), ["shared of a"]);
    assert_eq!(report.warnings, [""; 0]);
    assert_eq!(report.private_memories_left_out, 0);
    for name in ["brain.db", "brain.db-wal", "brain.db-shm"] {
        let entry = format!("raw/zeroclaw/memory/{name}");
        assert!(names(&archive).contains(&entry), "{entry}");
    }
}

/// An archive of an older alf holds the private rows of `a` as shared memories.
fn older_archive(tmp: &TempDir) -> PathBuf {
    let folder = TempDir::new().unwrap();
    let (install, db) = install(&folder, DB, V091);
    db.execute_batch(PRIVATE_ROWS).unwrap();
    db.execute_batch(
        "UPDATE memories SET principal_id = NULL, content = content || ' from the archive'",
    )
    .unwrap();
    let archive = tmp.path().join("older.alf");
    export(&install, "a", &archive);
    assert_eq!(contents(&archive).len(), 3);
    archive
}

#[test]
fn a_restore_keeps_the_private_rows_of_the_host() {
    for mode in [RestoreMode::Total, RestoreMode::Merge] {
        let tmp = TempDir::new().unwrap();
        let (install, db) = install(&tmp, DB, V091);
        db.execute_batch(PRIVATE_ROWS).unwrap();
        let archive = tmp.path().join("out.alf");
        export(&install, "a", &archive);
        let private = rows(&db, "principal_id IS NOT NULL");
        assert_eq!(private.len(), 3);
        let other = rows(&db, "agent_id = 'id-b'");

        let workspace = binding(&install, "a").workspace;
        for archive in [&archive, &older_archive(&tmp)] {
            db.execute_batch(
                "UPDATE memories SET content = 'changed' WHERE content LIKE 'shared of a%'",
            )
            .unwrap();
            let warnings = restore(archive, &workspace, mode);
            assert_eq!(
                warnings.iter().any(|w| w.starts_with("Kept 2 private")),
                contents(archive).len() == 3
            );
            assert_eq!(rows(&db, "principal_id IS NOT NULL"), private);
            assert_eq!(rows(&db, "agent_id = 'id-b'"), other);
            assert_eq!(rows(&db, "content = 'changed'").len(), 0);
            let shared = rows(&db, "agent_id = 'id-a' AND principal_id IS NULL");
            assert_eq!(shared.len(), 1, "{mode:?}");
        }
    }
}

/// The WAL file of an archive belongs to the database of the archive. Next to
/// the database of the host, SQLite would write its pages into that database.
#[test]
fn a_restore_adds_no_wal_file_to_the_database_of_the_host() {
    let source = TempDir::new().unwrap();
    let (from, _open) = install(&source, DB_IN_MEMORY, V082);
    let archive = source.path().join("out.alf");
    export(&from, "a", &archive);
    assert!(names(&archive).contains(&"raw/zeroclaw/memory/brain.db-wal".to_string()));

    let tmp = TempDir::new().unwrap();
    let (host, db) = install(&tmp, DB_IN_MEMORY, V091);
    db.execute_batch(PRIVATE_ROWS).unwrap();
    let before = rows(&db, "principal_id IS NOT NULL");
    drop(db);
    assert!(!host.join("memory/brain.db-wal").exists());
    restore(&archive, &binding(&host, "a").workspace, RestoreMode::Total);

    let db = Connection::open(host.join(DB_IN_MEMORY)).unwrap();
    assert_eq!(rows(&db, "principal_id IS NOT NULL"), before);

    // A new host gets all three files.
    let fresh = tmp.path().join("fresh");
    restore(&archive, &fresh, RestoreMode::Total);
    assert!(fresh.join("memory/brain.db-wal").exists());
    let db = Connection::open(fresh.join(DB_IN_MEMORY)).unwrap();
    assert_eq!(rows(&db, "1").len(), 2);
}
