//! The first sync of an agent whose ID another account already has, against a
//! mock service. The ID of a new agent comes from its workspace path, so two
//! hosts with the same path start with the same ID.

use std::fs;
use std::io::Cursor;
use std::path::PathBuf;

use alf_core::AlfReader;
use assert_cmd::cargo::cargo_bin_cmd;
use serde_json::Value;
use tempfile::TempDir;

mod common;

struct Host {
    home: TempDir,
    backend: common::MockBackend,
}

impl Host {
    /// OpenClaw workspaces, each with its mapping row and its ID file.
    fn new(agents: &[(&str, &str)]) -> Self {
        let home = TempDir::new().unwrap();
        let backend = common::MockBackend::start();
        common::seed_config(home.path(), &backend.url());
        let host = Self { home, backend };
        let mut config = fs::read_to_string(host.path(".alf/config.toml")).unwrap();
        for (name, id) in agents {
            let ws = host.path(name);
            fs::create_dir_all(&ws).unwrap();
            fs::write(ws.join("MEMORY.md"), "## One\n\nA fact.\n").unwrap();
            fs::write(ws.join(".alf-agent-id"), id).unwrap();
            config.push_str(&format!(
                "\n[[agents]]\nruntime = \"openclaw\"\nruntime_agent = \"{name}\"\n\
                 alf_agent_id = \"{id}\"\nworkspace = \"{}\"\nenabled = true\n",
                ws.display()
            ));
        }
        fs::write(host.path(".alf/config.toml"), config).unwrap();
        host
    }

    fn path(&self, name: &str) -> PathBuf {
        self.home.path().join(name)
    }

    fn alf(&self, args: &[&str]) -> Value {
        let mut cmd = cargo_bin_cmd!("alf");
        cmd.env("HOME", self.home.path()).args(args);
        let output = cmd.output().unwrap();
        serde_json::from_slice(&output.stdout).unwrap()
    }

    /// The ID of the workspace. The mapping must have the same one.
    fn agent_id(&self, name: &str) -> String {
        let id = fs::read_to_string(self.path(name).join(".alf-agent-id")).unwrap();
        let config = fs::read_to_string(self.path(".alf/config.toml")).unwrap();
        let config: toml::Value = toml::from_str(&config).unwrap();
        let rows = config["agents"].as_array().unwrap();
        let row = rows
            .iter()
            .find(|r| r["runtime_agent"].as_str() == Some(name));
        assert_eq!(row.unwrap()["alf_agent_id"].as_str(), Some(id.as_str()));
        id
    }

    fn vault(&self, id: &str) -> PathBuf {
        self.path(".alf/vault").join(id).join("credentials.json")
    }

    fn key(&self, id: &str) -> PathBuf {
        self.path(".openclaw/state").join(id).join(".alf-vault-key")
    }
}

const ID_A: &str = "cfef1150-5555-4555-8555-00000000000a";
const ID_B: &str = "cfef1150-5555-4555-8555-00000000000b";

#[test]
fn an_id_of_another_account_becomes_a_random_id() {
    let host = Host::new(&[("main", ID_A)]);
    host.backend.seed_foreign_agent(ID_A);
    host.alf(&["vault", "keygen", "--out", host.key(ID_A).to_str().unwrap()]);
    let secret = ["--service", "email", "--label", "me", "--secret", "hunter2"];
    let add = [&["vault", "add", "-r", "openclaw"][..], &secret].concat();
    assert_eq!(host.alf(&add)["ok"], true);

    let synced = host.alf(&["sync", "-r", "openclaw"]);

    assert_eq!(synced["ok"], true, "{synced}");
    let id = host.agent_id("main");
    assert_ne!(id, ID_A);
    assert_eq!(synced["agent"]["alf_agent_id"], id.as_str());
    assert_eq!(host.backend.own_agents(), [id.as_str()]);

    // The archive has the new ID, and the credential is in it.
    let snapshot = host.backend.snapshot_bytes(&id).unwrap();
    let mut archive = AlfReader::new(Cursor::new(snapshot)).unwrap();
    assert_eq!(archive.manifest().agent.id.to_string(), id);
    let vault = archive.read_credentials().unwrap().unwrap();
    assert_eq!(vault.credentials.len(), 1);

    // The vault and its key moved, and the key still opens the vault.
    assert!(!host.vault(ID_A).exists() && !host.key(ID_A).exists());
    let opened = host.alf(&[
        "vault",
        "decrypt",
        "-r",
        "openclaw",
        "--label",
        "me",
        "--yes-insecure",
    ]);
    assert!(opened.to_string().contains("hunter2"), "{opened}");
    #[cfg(unix)]
    for file in [host.vault(&id), host.key(&id)] {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{}", file.display());
    }

    // The next syncs keep the ID.
    fs::write(host.path("main/MEMORY.md"), "## One\n\nA new fact.\n").unwrap();
    let delta = host.alf(&["sync", "-r", "openclaw"]);
    assert_eq!(
        (&delta["ok"], &delta["sequence"]),
        (&true.into(), &2.into())
    );
    assert_eq!(host.agent_id("main"), id);
}

#[test]
fn sync_all_changes_only_the_id_in_use() {
    let host = Host::new(&[("one", ID_A), ("two", ID_B)]);
    host.backend.seed_foreign_agent(ID_B);

    let synced = host.alf(&["sync", "-r", "openclaw", "--all"]);

    assert_eq!(synced["ok"], true, "{synced}");
    assert_eq!(host.agent_id("one"), ID_A);
    let id = host.agent_id("two");
    assert_ne!(id, ID_B);
    assert_eq!(synced["results"][1]["alf_agent_id"], id.as_str());
}

#[test]
fn a_name_in_use_keeps_the_id_and_names_the_cause() {
    let host = Host::new(&[("main", ID_A)]);
    host.backend.seed_agent(ID_B, "main");

    let failed = host.alf(&["sync", "-r", "openclaw"]);

    assert_eq!(failed["code"], "registration_failed", "{failed}");
    let error = failed["error"].as_str().unwrap();
    assert!(error.contains("NAME 'main' is already in use"), "{error}");
    assert_eq!(host.agent_id("main"), ID_A);
}

/// Only a clear answer changes an ID. A fault of the service does not.
#[test]
fn a_fault_of_the_service_keeps_the_id() {
    let host = Host::new(&[("main", ID_A)]);
    host.backend.seed_foreign_agent(ID_A);
    host.backend.fail_agent_reads();

    let failed = host.alf(&["sync", "-r", "openclaw"]);

    assert_eq!(failed["code"], "registration_failed", "{failed}");
    assert_eq!(host.agent_id("main"), ID_A);
    assert!(host.backend.own_agents().is_empty());
}

/// The steps of case E3 in docs/how_alf_syncs.md for a different agent of the
/// same account.
#[test]
fn a_second_agent_of_the_account_gets_its_own_id_by_hand() {
    let host = Host::new(&[("main", ID_A)]);
    host.backend.seed_agent(ID_A, "other");

    let refused = host.alf(&["sync", "-r", "openclaw"]);
    let error = refused["error"].as_str().unwrap();
    assert!(error.contains("a different agent"), "{error}");
    assert_eq!(host.agent_id("main"), ID_A);

    let ws = host.path("main");
    fs::write(ws.join(".alf-agent-id"), ID_B).unwrap();
    let config = fs::read_to_string(host.path(".alf/config.toml")).unwrap();
    let without_row = config.split("[[agents]]").next().unwrap();
    fs::write(host.path(".alf/config.toml"), without_row).unwrap();

    host.alf(&["check", "-r", "openclaw", "-w", ws.to_str().unwrap()]);
    let synced = host.alf(&["sync", "-r", "openclaw"]);

    assert_eq!(synced["ok"], true, "{synced}");
    assert_eq!(synced["agent"]["alf_agent_id"], ID_B);
}
