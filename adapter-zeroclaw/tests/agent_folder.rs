//! ZeroClaw keeps the text files of each agent in its own folder,
//! `agents/<alias>/workspace` by default. They are in the backup of this agent,
//! come back byte for byte, and do not reach another agent.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use adapter_zeroclaw::ZeroClawAdapter;
use alf_core::delta::compute_delta;
use alf_core::include::IncludeList;
use alf_core::reconcile::reconcile;
use alf_core::{
    content_hash, Adapter, AgentBinding, AlfReader, Edit, Layer, MemoryRecord, MemoryType,
    Operation, Outcome,
};
use pretty_assertions::assert_eq;
use tempfile::TempDir;
use uuid::Uuid;

mod common;
use common::{make_brain_db, V091};

const AGENT: Uuid = Uuid::from_u128(0xA9);
const DB: &str = "data/memory/brain.db";
const TWO_AGENTS: &str = "[agents.a]\nenabled = true\n\n[agents.b]\nenabled = true\n";
const NAMES: [&str; 7] = [
    "SOUL.md",
    "IDENTITY.md",
    "AGENTS.md",
    "USER.md",
    "TOOLS.md",
    "HEARTBEAT.md",
    "MEMORY.md",
];

struct Install {
    _tmp: TempDir,
    path: PathBuf,
}

/// What an archive holds, without the schema of the database.
struct Archive {
    raw: BTreeMap<String, Vec<u8>>,
    records: Vec<MemoryRecord>,
    soul: Option<String>,
    user: Option<String>,
    warnings: Vec<String>,
    _tmp: TempDir,
    file: PathBuf,
}

impl Archive {
    fn has(&self, content: &str) -> bool {
        self.records.iter().any(|r| r.content == content)
    }
}

impl Install {
    /// An install with the agents `a` and `b` in one database, and no files.
    fn new(config: &str) -> Self {
        common::isolate_home();
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("zeroclaw");
        fs::create_dir(&path).unwrap();
        make_brain_db(&path.join(DB), V091);
        let install = Self { _tmp: tmp, path };
        install.write("config.toml", config);
        install
    }

    /// An install in which each agent has all files in its default folder.
    fn with_files() -> Self {
        let install = Self::new(TWO_AGENTS);
        for alias in ["a", "b"] {
            for name in NAMES {
                install.write(&own(alias, name), &text(alias, name));
            }
        }
        install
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

    fn export(&self, alias: &str) -> Archive {
        let tmp = TempDir::new().unwrap();
        let file = tmp.path().join("out.alf");
        let report = ZeroClawAdapter
            .export_agent(&self.binding(alias), AGENT, &file)
            .unwrap();
        let mut reader = AlfReader::new(fs::File::open(&file).unwrap()).unwrap();
        let mut raw = BTreeMap::new();
        for name in reader.file_names() {
            if let Some(path) = name.strip_prefix("raw/zeroclaw/") {
                if path != ".alf-brain-db-schema.json" {
                    raw.insert(path.to_string(), reader.read_raw_entry(&name).unwrap());
                }
            }
        }
        let identity = reader.read_identity().unwrap();
        let principals = reader.read_principals().unwrap();
        Archive {
            raw,
            records: reader.read_all_memory().unwrap(),
            soul: identity.and_then(|i| i.prose?.soul),
            user: principals
                .and_then(|mut doc| doc.principals.remove(0).profile.prose?.user_profile),
            warnings: report.warnings,
            _tmp: tmp,
            file,
        }
    }

    fn apply(&self, alias: &str, edit: Edit) -> Outcome {
        let results = ZeroClawAdapter
            .apply_edits(&self.binding(alias), AGENT, &[edit])
            .unwrap();
        results.into_iter().next().unwrap().outcome
    }

    #[track_caller]
    fn refuses(&self, alias: &str, edit: Edit, part: &str) {
        match self.apply(alias, edit) {
            Outcome::Failed { reason } => assert!(reason.contains(part), "{reason}"),
            other => panic!("not failed: {other:?}"),
        }
    }
}

fn own(alias: &str, name: &str) -> String {
    format!("agents/{alias}/workspace/{name}")
}

fn text(alias: &str, name: &str) -> String {
    format!("intro of {name}\r\n\r\n## Of {alias}\nfile {name} of {alias}  \n\n")
}

fn edit(layer: Layer, operation: Operation, target: Option<(&str, &str)>, new: &str) -> Edit {
    Edit {
        id: Uuid::now_v7(),
        layer,
        operation,
        target_key: target.map(|(key, _)| key.to_string()),
        content: Some(new.to_string()),
        content_hash: Some(content_hash(new)),
        base_hash: target.map(|(_, base)| content_hash(base)),
        note_for: None,
    }
}

fn soul_edit(base: &str) -> Edit {
    edit(
        Layer::Identity,
        Operation::Update,
        Some(("soul", base)),
        "new",
    )
}

#[test]
fn each_agent_has_its_own_files_in_its_backup() {
    let install = Install::with_files();
    // The older layout next to the new one.
    install.write("SOUL.md", "old soul");
    install.write("MEMORY.md", "## Old\nold memory\n");

    for (alias, other) in [("a", "b"), ("b", "a")] {
        let archive = install.export(alias);
        assert_eq!(archive.warnings, [""; 0]);
        for name in NAMES {
            let bytes = &archive.raw[&own(alias, name)];
            assert_eq!(bytes, text(alias, name).as_bytes());
        }
        let own_files = NAMES.iter().map(|name| own(alias, name));
        let mut expected: Vec<String> = own_files.collect();
        expected.extend(["SOUL.md".into(), "config.toml".into()]);
        expected.sort();
        assert_eq!(archive.raw.keys().cloned().collect::<Vec<_>>(), expected);

        assert_eq!(archive.soul, Some(text(alias, "SOUL.md")));
        assert_eq!(archive.user, Some(text(alias, "USER.md")));
        assert!(archive.has(&format!("shared of {alias}")));
        assert!(archive.has("intro of MEMORY.md\n"));
        let section = format!("## Of {alias}\nfile MEMORY.md of {alias}  \n");
        let record = archive.records.iter().find(|r| r.content == section);
        assert_eq!(record.unwrap().memory_type, MemoryType::Semantic);
        assert_eq!(archive.records.len(), 3);
        for record in &archive.records {
            assert!(!record.content.contains(&format!("of {other}")));
        }
    }
}

#[test]
fn a_restore_brings_the_files_of_the_agent_back() {
    let archive = Install::with_files().export("a");

    // A new host, on which ZeroClaw wrote its templates.
    let host = Install::new(TWO_AGENTS);
    for alias in ["a", "b"] {
        host.write(&own(alias, "SOUL.md"), "template");
    }
    host.write("SOUL.md", "soul of the host");
    let workspace = host.binding("a").workspace;
    ZeroClawAdapter.import(&archive.file, &workspace).unwrap();
    for name in NAMES {
        assert_eq!(host.text(&own("a", name)), text("a", name));
    }
    assert_eq!(host.text(&own("b", "SOUL.md")), "template");
    assert!(!host.path.join(own("b", "USER.md")).exists());
    assert!(!host.path.join("USER.md").exists());
    assert_eq!(host.text("SOUL.md"), "soul of the host");

    // The export of the restored agent gives the same backup.
    let again = host.export("a");
    assert_eq!(
        again.raw[&own("a", "SOUL.md")],
        text("a", "SOUL.md").as_bytes()
    );
    let ids = |archive: &Archive| {
        let mut ids: Vec<Uuid> = archive.records.iter().map(|r| r.id).collect();
        ids.sort();
        ids
    };
    assert_eq!(ids(&again), ids(&archive));

    // A new host with nothing on it.
    let empty = TempDir::new().unwrap();
    ZeroClawAdapter.import(&archive.file, empty.path()).unwrap();
    for name in NAMES {
        let file = empty.path().join(own("a", name));
        assert_eq!(fs::read(file).unwrap(), text("a", name).as_bytes());
    }
}

/// The Markdown backend writes no alias into the archive.
#[test]
fn the_files_come_back_with_the_markdown_backend() {
    let config = "[memory]\nbackend = \"markdown\"\n[agents.a]\n[agents.b]\n";
    let install = Install::new(config);
    install.write(&own("a", "SOUL.md"), "soul");
    let archive = install.export("a");
    install.write(&own("a", "SOUL.md"), "template");
    let workspace = install.binding("a").workspace;
    ZeroClawAdapter.import(&archive.file, &workspace).unwrap();
    assert_eq!(install.text(&own("a", "SOUL.md")), "soul");
}

/// Without files in the folder of the agent, the backup is as before.
#[test]
fn the_older_layout_gives_the_same_backup() {
    let install = Install::new(TWO_AGENTS);
    for name in NAMES {
        install.write(name, &text("all", name));
    }
    install.write("memory/notes.md", "note");
    for alias in ["a", "b"] {
        let archive = install.export(alias);
        assert_eq!(archive.warnings, [""; 0]);
        assert_eq!(
            archive.raw.keys().collect::<Vec<_>>(),
            [
                "AGENTS.md",
                "HEARTBEAT.md",
                "IDENTITY.md",
                "SOUL.md",
                "TOOLS.md",
                "USER.md",
                "config.toml",
                "memory/notes.md"
            ]
        );
        assert_eq!(archive.soul, Some(text("all", "SOUL.md")));
        assert_eq!(archive.user, Some(text("all", "USER.md")));
        assert_eq!(archive.records.len(), 1);
    }
}

/// A second sync with no change has nothing to upload, also when the first sync
/// is the one of an older alf.
#[test]
fn unchanged_files_make_no_second_delta() {
    let install = Install::with_files();
    let first = install.export("a");
    // The time of a file is not a change.
    install.write(&own("a", "MEMORY.md"), &text("a", "MEMORY.md"));
    let second = install.export("a");
    assert_eq!(first.raw, second.raw);
    let outcome = reconcile(&first.records, second.records);
    assert_eq!(compute_delta(&first.records, &outcome.records), []);
}

#[test]
fn a_workspace_path_in_the_config() {
    let install = Install::with_files();
    let config = |a: &Path, b: &str| {
        let a = a.display();
        install.write(
            "config.toml",
            &format!("[agents.a.workspace]\npath = \"{a}\"\n\n[agents.b]\n{b}"),
        );
    };
    let has_no_own_files = |alias: &str, reason: &str| {
        let archive = install.export(alias);
        assert_eq!(archive.raw.keys().collect::<Vec<_>>(), ["config.toml"]);
        assert_eq!(archive.soul, None);
        assert_eq!(archive.warnings.len(), 1);
        assert!(
            archive.warnings[0].contains(reason),
            "{:?}",
            archive.warnings
        );
    };

    // Below the install folder.
    install.write("homes/a/SOUL.md", "custom");
    config(&install.path.join("homes/a"), "");
    let archive = install.export("a");
    assert_eq!(archive.soul.as_deref(), Some("custom"));
    assert_eq!(
        archive.raw.keys().collect::<Vec<_>>(),
        ["config.toml", "homes/a/SOUL.md"]
    );
    install.write("homes/a/SOUL.md", "template");
    let workspace = install.binding("a").workspace;
    ZeroClawAdapter.import(&archive.file, &workspace).unwrap();
    assert_eq!(install.text("homes/a/SOUL.md"), "custom");

    // Two agents in one folder.
    let path = install.path.join("homes/a");
    let same = format!("[agents.b.workspace]\npath = \"{}\"\n", path.display());
    config(&path, &same);
    has_no_own_files("a", "a folder of the agent `b`");
    has_no_own_files("b", "a folder of the agent `a`");

    // Outside the install folder.
    let outside = TempDir::new().unwrap();
    config(outside.path(), "");
    has_no_own_files("a", "outside the ZeroClaw folder");

    // The default folder of another agent. That agent keeps its files.
    config(&install.path.join("agents/b/workspace"), "");
    has_no_own_files("a", "a folder of the agent `b`");
    let archive = install.export("b");
    assert_eq!(archive.soul, Some(text("b", "SOUL.md")));
    install.refuses(
        "b",
        soul_edit(&text("b", "SOUL.md")),
        "belongs also to the agent `a`",
    );

    // The install folder itself: its files are in each backup, as before. Only
    // MEMORY.md is new, and it belongs to one agent.
    config(&install.path, "");
    install.write("SOUL.md", "root soul");
    install.write("MEMORY.md", "## Root\nmemory\n");
    let archive = install.export("a");
    assert_eq!(
        archive.raw.keys().collect::<Vec<_>>(),
        ["MEMORY.md", "SOUL.md", "config.toml"]
    );
    assert_eq!(archive.soul.as_deref(), Some("root soul"));
    assert!(archive.has("## Root\nmemory"));
    assert!(!install.export("b").raw.contains_key("MEMORY.md"));
}

#[test]
#[cfg(unix)]
fn a_link_to_the_folder_of_another_agent_is_not_followed() {
    let install = Install::with_files();
    let folder = install.path.join("agents/b/workspace");
    fs::remove_dir_all(&folder).unwrap();
    std::os::unix::fs::symlink(install.path.join("agents/a/workspace"), &folder).unwrap();
    // The pin of the agent ID is in the same folder, so only the preview runs.
    let preview = ZeroClawAdapter.enumerate_workspace(&folder).unwrap();
    let paths: Vec<_> = preview.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["config.toml", ".alf-brain-db-schema.json"]);
    assert_eq!(preview.memory_records, 1);
    assert_eq!(preview.warnings.len(), 1, "{:?}", preview.warnings);
    assert!(preview.warnings[0].contains("symbolic link"));
    install.refuses(
        "a",
        soul_edit(&text("a", "SOUL.md")),
        "belongs also to the agent `b`",
    );
}

#[test]
fn alfignore_leaves_the_files_out_of_each_layer() {
    let install = Install::with_files();
    install.write(".alfignore", "agents/*/workspace/USER.md\nMEMORY.md\n");
    let archive = install.export("a");
    assert!(!archive.raw.contains_key(&own("a", "USER.md")));
    assert!(!archive.raw.contains_key(&own("a", "MEMORY.md")));
    assert!(archive.raw.contains_key(&own("a", "SOUL.md")));
    assert_eq!(archive.user, None);
    assert_eq!(archive.records.len(), 1);
}

/// The agents of an install share the list of tracked files.
#[test]
fn a_tracked_file_in_the_folder_of_an_agent_belongs_to_this_agent() {
    let install = Install::with_files();
    let mut list = IncludeList::default();
    for alias in ["a", "b"] {
        install.write(&own(alias, "notes.txt"), alias);
        list.add(&own(alias, "notes.txt"));
        list.add(&own(alias, "SOUL.md"));
    }
    install.write("shared.txt", "both");
    list.add("shared.txt");
    list.save(&install.path).unwrap();
    for (alias, other) in [("a", "b"), ("b", "a")] {
        let raw = install.export(alias).raw;
        assert!(raw.contains_key(&own(alias, "notes.txt")));
        assert!(raw.contains_key("shared.txt"));
        let folder = own(other, "");
        assert!(!raw.keys().any(|path| path.starts_with(&folder)));
    }
}

#[test]
fn edits_reach_the_files_of_the_agent() {
    let install = Install::with_files();
    let archive = install.export("a");
    let user = alf_core::ids::principal_id(AGENT, "human").to_string();
    for (edit, name) in [
        (soul_edit(&text("a", "SOUL.md")), "SOUL.md"),
        (
            edit(
                Layer::Principal,
                Operation::Update,
                Some((&user, &text("a", "USER.md"))),
                "new",
            ),
            "USER.md",
        ),
    ] {
        let outcome = install.apply("a", edit);
        let Outcome::Applied { wrote, .. } = outcome else {
            panic!("{outcome:?}");
        };
        assert_eq!(wrote, [install.path.join(own("a", name))]);
        assert!(install.text(&own("a", name)).starts_with("new"));
        assert_eq!(install.text(&own("b", name)), text("b", name));
    }

    let section = archive.records.iter().find(|r| r.content.contains("## Of"));
    let section = section.unwrap();
    let key = section.id.to_string();
    let target = Some((key.as_str(), section.content.as_str()));
    let update = edit(Layer::Memory, Operation::Update, target, "## Of a\nzebra");
    let outcome = install.apply("a", update);
    assert!(matches!(outcome, Outcome::Applied { .. }), "{outcome:?}");
    assert_eq!(
        install.text(&own("a", "MEMORY.md")),
        "intro of MEMORY.md\r\n\r\n## Of a\nzebra  \n\n"
    );
    assert!(install.export("a").has("## Of a\nzebra  \n"));

    // The agent has the SQLite backend: a new memory is a row.
    let create = edit(Layer::Memory, Operation::Create, None, "a new fact");
    install.apply("a", create);
    assert!(!install.text(&own("a", "MEMORY.md")).contains("a new fact"));
    assert!(install.export("a").has("a new fact"));
}

#[test]
fn a_new_memory_goes_into_the_file_with_the_markdown_backend() {
    for config in [
        "[memory]\nbackend = \"markdown\"\n[agents.a]\n[agents.b]\n",
        "[agents.a.memory]\nbackend = \"markdown\"\n[agents.b]\n",
    ] {
        let install = Install::with_files();
        install.write("config.toml", config);
        let create = edit(Layer::Memory, Operation::Create, None, "## Fact\nzebra");
        let outcome = install.apply("a", create.clone());
        let Outcome::Applied {
            target_key,
            written_hash,
            wrote,
        } = outcome
        else {
            panic!("{outcome:?}");
        };
        assert_eq!(wrote, [install.path.join(own("a", "MEMORY.md"))]);
        let before = text("a", "MEMORY.md");
        assert_eq!(
            install.text(&own("a", "MEMORY.md")),
            format!("{before}## Fact\r\nzebra\r\n")
        );
        let archive = install.export("a");
        let record = archive.records.iter().find(|r| r.content.contains("zebra"));
        let record = record.unwrap();
        assert_eq!(record.id.to_string(), target_key);
        assert_eq!(Some(content_hash(&record.content)), written_hash);
        assert!(matches!(
            install.apply("a", create),
            Outcome::AlreadyApplied { .. }
        ));
        assert_eq!(install.text(&own("b", "MEMORY.md")), text("b", "MEMORY.md"));
    }
}

#[test]
fn the_watch_loop_sees_the_files_of_the_agent() {
    let install = Install::with_files();
    let roots = |workspace: &Path| {
        let specs = ZeroClawAdapter.watch_paths(workspace);
        let spec = specs.into_iter().find(|s| s.id == "agent-files").unwrap();
        assert!(!spec.tracked);
        spec.roots
    };
    let files = |alias: &'static str| NAMES.map(|name| install.path.join(own(alias, name)));
    let sorted = |mut paths: Vec<PathBuf>| {
        paths.sort();
        paths
    };
    assert_eq!(
        sorted(roots(&install.binding("a").workspace)),
        sorted(files("a").to_vec())
    );
    // The install folder does not name an agent.
    assert_eq!(
        sorted(roots(&install.path)),
        sorted([files("a"), files("b")].concat())
    );
}
