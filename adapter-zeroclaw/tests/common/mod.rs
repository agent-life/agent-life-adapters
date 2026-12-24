//! Shared test helpers for the ZeroClaw adapter integration suites.
//!
//! Each integration test is its own crate, so a helper used by some suites but
//! not others reads as dead code in the suites that skip it. Allow it here.
#![allow(dead_code)]

use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use rusqlite::Connection;
use tempfile::TempDir;

/// Point `HOME` at a clean temp dir for the whole test process, set exactly
/// once before any vault access. `import()` writes credentials to
/// `$HOME/.alf/vault`, and `export()` reads `$HOME/.alf/vault` — without this,
/// import tests would read or rewrite the developer's real vault. Mirrors the
/// OpenClaw adapter's `common::isolate_home`.
pub fn isolate_home() {
    static TEST_HOME: OnceLock<TempDir> = OnceLock::new();
    TEST_HOME.get_or_init(|| {
        let home = TempDir::new().unwrap();
        std::env::set_var("HOME", home.path());
        std::env::remove_var("ALF_HOME");
        home
    });
}

/// Build a minimal Markdown-backend ZeroClaw home under `root`:
///
/// ```text
/// root/
///   config.toml            (backend = "markdown")
///   workspace/
///     SOUL.md IDENTITY.md AGENTS.md USER.md TOOLS.md HEARTBEAT.md
///     memory/2026-01-15.md
/// ```
///
/// Returns the install root (`root`) — the `-w` argument the adapter's
/// `export`/`import` expect. The Markdown backend keeps the fixture hermetic
/// (no SQLite seeding required) while still exercising the memory layer. The
/// layout is flat (config + files directly under the root), matching the
/// real/harness ZeroClaw install.
pub fn make_markdown_home(root: &Path) -> std::path::PathBuf {
    fs::create_dir_all(root.join("memory")).unwrap();

    fs::write(
        root.join("config.toml"),
        "schema_version = 3\n\n[memory]\nbackend = \"markdown\"\nauto_save = true\n\n[identity]\nformat = \"openclaw\"\n\n[secrets]\nencrypt = false\n",
    )
    .unwrap();

    fs::write(root.join("SOUL.md"), "# Aria\n\n_assistant_\n").unwrap();
    fs::write(
        root.join("IDENTITY.md"),
        "# IDENTITY.md\n\n- **Name:** Aria\n- **Runtime:** zeroclaw\n",
    )
    .unwrap();
    fs::write(root.join("AGENTS.md"), "# AGENTS.md\n\nWorkspace home.\n").unwrap();
    fs::write(
        root.join("USER.md"),
        "# USER.md - About Sam\n\n- **Name:** Sam\n",
    )
    .unwrap();
    fs::write(root.join("TOOLS.md"), "# TOOLS.md\n\nEmail via himalaya.\n").unwrap();
    fs::write(
        root.join("HEARTBEAT.md"),
        "# HEARTBEAT.md\n\nCheck markers.\n",
    )
    .unwrap();
    fs::write(
        root.join("memory/2026-01-15.md"),
        "# 2026-01-15\n\nSam prefers concise replies.\n",
    )
    .unwrap();

    root.to_path_buf()
}

/// The `brain.db` schema that ZeroClaw 0.8.2 wrote. It has no private rows.
pub const V082: &str = include_str!("../../testkit/captured/brain.db.schema.sql");
/// The `brain.db` schema that ZeroClaw 0.9.1 wrote.
pub const V091: &str = include_str!("../../testkit/captured/brain.db.schema-0.9.1.sql");

/// Make a `brain.db` in WAL mode with the agents `a` and `b` and one shared
/// memory for each. While the returned connection is open, the rows are only in
/// the WAL file.
pub fn make_brain_db(file: &Path, schema: &str) -> Connection {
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
        "INSERT INTO agents VALUES ('id-a', 'a', '2026-01-01'), ('id-b', 'b', '2026-01-02'); \
         INSERT INTO memories (id, key, content, created_at, updated_at, agent_id) VALUES \
         ('00000000-0000-0000-0000-00000000000a', 'deploy', 'shared of a', \
          '2026-01-15T10:00:00Z', '2026-01-15T10:00:00Z', 'id-a'), \
         ('00000000-0000-0000-0000-00000000000b', 'deploy', 'shared of b', \
          '2026-01-15T10:00:00Z', '2026-01-15T10:00:00Z', 'id-b')",
    )
    .unwrap();
    db
}
