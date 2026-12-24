//! Approved edits against a live workspace (specification Section 6.5).
//!
//! The oracle is the real export: after each edit it must show the
//! `written_hash` of the result at the place of the target, and every other
//! record and every other byte unchanged.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use adapter_openclaw::OpenClawAdapter;
use alf_core::reconcile::{reconcile_with_hints, UpdateHint};
use alf_core::{
    content_hash, Adapter, AlfReader, Edit, Layer, MemoryRecord, MemoryType, Operation, Outcome,
};
use pretty_assertions::assert_eq;
use tempfile::TempDir;
use uuid::Uuid;
use walkdir::WalkDir;

const AGENT: Uuid = Uuid::from_u128(0xA2);

struct Workspace {
    _tmp: TempDir,
    path: PathBuf,
}

/// What an export shows: records in file order, and the other targets.
#[derive(Debug)]
struct Exported {
    records: Vec<MemoryRecord>,
    prose: BTreeMap<String, String>,
}

impl Exported {
    fn in_file(&self, file: &str) -> Vec<&MemoryRecord> {
        self.records
            .iter()
            .filter(|r| r.source.origin_file.as_deref() == Some(file))
            .collect()
    }

    /// (file, content hash) of each record.
    fn hashes(&self) -> Vec<(String, String)> {
        self.records
            .iter()
            .map(|r| {
                let file = r.source.origin_file.clone().unwrap();
                (file, content_hash(&r.content))
            })
            .collect()
    }

    fn index(&self, id: &str) -> usize {
        self.records
            .iter()
            .position(|r| r.id.to_string() == id)
            .unwrap()
    }
}

impl Workspace {
    fn new(files: &[(&str, &str)]) -> Self {
        common::isolate_home();
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("workspace");
        fs::create_dir(&path).unwrap();
        let ws = Self { _tmp: tmp, path };
        for (name, text) in files {
            ws.write(name, text);
        }
        ws
    }

    /// A copy of the fixture `standard`.
    fn standard() -> Self {
        let ws = Self::new(&[]);
        let fixture = Path::new("tests/fixtures/standard");
        for entry in WalkDir::new(fixture).into_iter().map(Result::unwrap) {
            // An export in another test writes its agent ID into the fixture.
            if entry.file_type().is_file() && entry.file_name() != ".alf-agent-id" {
                let name = entry.path().strip_prefix(fixture).unwrap();
                ws.write(
                    name.to_str().unwrap(),
                    &fs::read_to_string(entry.path()).unwrap(),
                );
            }
        }
        ws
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
        let binding = &OpenClawAdapter.discover_agents(&self.path).unwrap()[0];
        OpenClawAdapter
            .export_agent(binding, AGENT, &archive)
            .unwrap();
        let mut reader = AlfReader::new(fs::File::open(&archive).unwrap()).unwrap();

        let mut records = reader.read_all_memory().unwrap();
        records.sort_by_key(|r| {
            let line = r.raw_source_format.as_ref().unwrap()["line_start"].as_u64();
            (r.source.origin_file.clone(), line)
        });
        let mut prose = BTreeMap::new();
        if let Some(blocks) = reader.read_identity().unwrap().and_then(|i| i.prose) {
            for (key, text) in [
                ("soul", blocks.soul),
                ("identity_profile", blocks.identity_profile),
                ("operating_instructions", blocks.operating_instructions),
            ] {
                prose.extend(text.map(|t| (key.to_string(), t)));
            }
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

    /// Every file and its bytes, without the agent ID file of the export.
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
            .collect()
    }

    fn apply(&self, edits: &[Edit]) -> Vec<Outcome> {
        let binding = &OpenClawAdapter.discover_agents(&self.path).unwrap()[0];
        let results = OpenClawAdapter.apply_edits(binding, AGENT, edits).unwrap();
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
        assert_eq!(wrote, &[self.path.join(file)]);

        // Only this file changed, and no temporary file is left.
        let mut after_bytes = self.bytes();
        assert_ne!(bytes.remove(file), after_bytes.remove(file));
        assert_eq!(bytes, after_bytes);

        // The export shows exactly the written hash at the target.
        let after = self.export();
        if edit.layer == Layer::Memory {
            assert_eq!(before.prose, after.prose);
            let mut expected = before.hashes();
            match edit.operation {
                Operation::Update => {
                    expected[before.index(target_key)].1 = written_hash.clone().unwrap()
                }
                Operation::Delete => {
                    assert_eq!(written_hash, &None);
                    expected.remove(before.index(target_key));
                }
                Operation::Create => {
                    let at = after.index(target_key);
                    let entry = (file.to_string(), written_hash.clone().unwrap());
                    expected.insert(at, entry);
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
            let again = self.apply(&[edit]).remove(0);
            assert_eq!(
                again,
                Outcome::AlreadyApplied {
                    target_key: target_key.clone(),
                    written_hash: written_hash.clone(),
                }
            );
            assert_eq!(self.export().hashes(), after.hashes());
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

/// The section files: update and delete change only the section.
#[test]
fn section_update_and_delete() {
    for file in [
        "MEMORY.md",
        "memory/gating-policies.md",
        "memory/project-clawsmith.md",
    ] {
        let ws = Workspace::standard();
        for index in 0..ws.export().in_file(file).len() {
            let exported = ws.export();
            let record = exported.in_file(file)[index];
            ws.apply_one(update(record, &format!("## New {index}\n\ntext\n")), file);
        }
        while let Some(record) = ws.export().in_file(file).first() {
            ws.apply_one(delete(record), file);
        }
        assert!(ws.path.join(file).is_file());
    }
}

#[test]
fn section_edit_text() {
    let ws = Workspace::standard();
    let exported = ws.export();
    ws.apply_one(
        update(exported.in_file("MEMORY.md")[0], "## Fact 1\nCorrected."),
        "MEMORY.md",
    );
    assert_eq!(
        ws.text("MEMORY.md"),
        "# Curated Memories\n\n## Fact 1\nCorrected.\n\n## Fact 2\nAnother important thing."
    );
}

/// One-record files: update and delete change only the file.
#[test]
fn one_record_files() {
    for file in [
        "memory/procedures/morning-standup.md",
        "memory/curated/postgres-rls.md",
        "memory/active-context.md",
        "memory/other.md",
    ] {
        let ws = Workspace::standard();
        ws.write("memory/other.md", "loose note\r\n");
        // Several headings are fine: the file is one record.
        let text = "# New\n\n## One\n1\n\n## Two\r\n2";
        ws.apply_one(update(ws.export().in_file(file)[0], text), file);
        assert_eq!(ws.text(file).trim_end(), text);
        let reason = ws.refuse_reason(update(ws.export().in_file(file)[0], " \n"));
        assert_eq!(reason, "the edit has no text");
        ws.apply_one(delete(ws.export().in_file(file)[0]), file);
        assert!(!ws.path.join(file).exists());
    }
}

#[test]
fn identity_and_user_profile() {
    let ws = Workspace::standard();
    let user = alf_core::ids::principal_id(AGENT, "human").to_string();
    for (layer, key, file) in [
        (Layer::Identity, "soul", "SOUL.md"),
        (Layer::Identity, "identity_profile", "IDENTITY.md"),
        (Layer::Identity, "operating_instructions", "AGENTS.md"),
        (Layer::Principal, user.as_str(), "USER.md"),
    ] {
        let base = ws.export().prose[key].clone();
        let new = update_prose(layer, key, &base, "# New\n\n## A\ntext");
        ws.apply_one(new.clone(), file);
        assert!(matches!(ws.refuse(new), Outcome::AlreadyApplied { .. }));

        let conflict = ws.refuse(update_prose(layer, key, &base, "other"));
        let current_hash = content_hash("# New\n\n## A\ntext");
        assert_eq!(conflict, Outcome::NeedsReview { current_hash });

        for operation in [Operation::Create, Operation::Delete] {
            let reason = ws.refuse_reason(edit(layer, operation, Some(key), Some("x")));
            assert!(reason.contains("accept only an update"), "{reason}");
        }

        fs::remove_file(ws.path.join(file)).unwrap();
        let reason = ws.refuse_reason(update_prose(layer, key, "", "x"));
        assert!(reason.contains("does not hold the target"), "{reason}");
    }
    // A key of one layer is no key of another layer.
    for (layer, key) in [
        (Layer::Memory, "soul"),
        (Layer::Identity, user.as_str()),
        (Layer::Identity, "custom_block"),
    ] {
        ws.refuse_reason(update_prose(layer, key, "", "x"));
    }
}

#[test]
fn create_adds_a_section_at_the_end_of_memory_md() {
    let ws = Workspace::standard();
    let old = ws.text("MEMORY.md");
    ws.apply_one(create("## Deploys\nShip on Tuesdays.\n"), "MEMORY.md");
    assert_eq!(
        ws.text("MEMORY.md"),
        format!("{old}\n\n## Deploys\nShip on Tuesdays.\n")
    );
    let exported = ws.export();
    let record = *exported.in_file("MEMORY.md").last().unwrap();
    assert_eq!(record.memory_type, MemoryType::Semantic);

    // A text without a heading gets one, so the written hash differs.
    let Outcome::Applied { written_hash, .. } =
        ws.apply_one(create("Prefers short answers."), "MEMORY.md")
    else {
        unreachable!()
    };
    assert_ne!(written_hash, Some(content_hash("Prefers short answers.")));
    let exported = ws.export();
    let (heading, body) = exported
        .in_file("MEMORY.md")
        .last()
        .unwrap()
        .content
        .split_once('\n')
        .unwrap();
    assert!(heading.starts_with("## Note 20"), "{heading}");
    assert_eq!(body, "Prefers short answers.");
}

#[test]
fn create_makes_a_missing_memory_md() {
    let ws = Workspace::new(&[("SOUL.md", "soul")]);
    ws.apply_one(create("## A\none"), "MEMORY.md");
    assert_eq!(ws.text("MEMORY.md"), "## A\none\n");
}

#[test]
fn create_finds_its_record_on_a_later_day() {
    let ws = Workspace::new(&[("MEMORY.md", "## Note 2020-01-31\nline 1\nline 2\n")]);
    let id = ws.export().records[0].id.to_string();
    let outcome = ws.refuse(create("line 1\r\nline 2"));
    assert_eq!(
        outcome,
        Outcome::AlreadyApplied {
            target_key: id,
            written_hash: Some(content_hash("## Note 2020-01-31\nline 1\nline 2")),
        }
    );
}

/// A new text that would split becomes one record: its headings go down.
#[test]
fn create_with_several_headings_is_one_record() {
    let ws = Workspace::new(&[("MEMORY.md", "## Old\r\ntext\r\n")]);
    ws.apply_one(
        create("# Deploys\n\n## When\nTuesdays.\n\n## How\n```\n## a comment\n```\n"),
        "MEMORY.md",
    );
    let deploys = "## Old\r\ntext\r\n\r\n## Deploys\r\n\r\n### When\r\nTuesdays.\r\n\r\n\
                   ### How\r\n```\r\n## a comment\r\n```\r\n";
    assert_eq!(ws.text("MEMORY.md"), deploys);

    let two = "## A\none\n\n### B\ntwo\n\n## C\nthree";
    ws.apply_one(create(two), "MEMORY.md");
    let text = ws.text("MEMORY.md");
    let new = text.strip_prefix(deploys).unwrap();
    assert!(new.starts_with("\r\n## Note 20"), "{new}");
    let body = "\r\n### A\r\none\r\n\r\n#### B\r\ntwo\r\n\r\n### C\r\nthree\r\n";
    assert!(new.ends_with(body), "{new}");

    // Another text is another record.
    ws.apply_one(create("## A\none\n\n### B\ntwo\n\n## C\nfour"), "MEMORY.md");
    assert_eq!(ws.export().records.len(), 4);

    // The second run on a later day.
    let stored = "## Note 2020-01-31\n### A\none\n\n#### B\ntwo\n\n### C\nthree";
    let ws = Workspace::new(&[("MEMORY.md", stored)]);
    let target_key = ws.export().records[0].id.to_string();
    let written_hash = Some(content_hash(stored));
    assert_eq!(
        ws.refuse(create(two)),
        Outcome::AlreadyApplied {
            target_key,
            written_hash
        }
    );
}

#[test]
fn conflict_and_gone_targets() {
    let ws = Workspace::standard();
    let exported = ws.export();
    let record = exported.in_file("MEMORY.md")[0];
    let current_hash = content_hash(&record.content);

    let mut stale = update(record, "## Fact 1\nnew");
    stale.base_hash = Some(content_hash("an older text"));
    let review = Outcome::NeedsReview {
        current_hash: current_hash.clone(),
    };
    assert_eq!(ws.refuse(stale.clone()), review);
    stale.base_hash = None;
    assert_eq!(ws.refuse(stale), review);
    let mut stale = delete(record);
    stale.base_hash = Some(content_hash("an older text"));
    assert_eq!(ws.refuse(stale), review);

    // The store already holds the text, whatever the base is.
    let mut same = update(record, &format!("{}\r\n \n", record.content));
    same.base_hash = Some(content_hash("an older text"));
    let target_key = record.id.to_string();
    assert_eq!(
        ws.refuse(same),
        Outcome::AlreadyApplied {
            target_key: target_key.clone(),
            written_hash: Some(current_hash),
        }
    );

    ws.write("MEMORY.md", "# Curated Memories\n");
    let reason = ws.refuse_reason(update(record, "## Fact 1\nnew"));
    assert!(reason.contains("does not hold the target"), "{reason}");
    assert_eq!(
        ws.refuse(delete(record)),
        Outcome::AlreadyApplied {
            target_key,
            written_hash: None,
        }
    );
}

#[test]
fn line_ends_and_byte_order_mark_stay() {
    let ws = Workspace::new(&[(
        "MEMORY.md",
        "\u{feff}# Title\r\n\r\nintro\r\n\r\n## A\r\none\r\n\r\n## B\ntwo\n\n## C\r\nthree",
    )]);
    let exported = ws.export();
    let records = exported.in_file("MEMORY.md");
    ws.apply_one(update(records[1], "## A\nx\ny"), "MEMORY.md");
    ws.apply_one(update(records[2], "## B\r\nx\r\ny"), "MEMORY.md");
    ws.apply_one(update(records[3], "## C\nz"), "MEMORY.md");
    ws.apply_one(create("## D\nx\ny"), "MEMORY.md");
    assert_eq!(
        ws.text("MEMORY.md"),
        "\u{feff}# Title\r\n\r\nintro\r\n\r\n## A\r\nx\r\ny\r\n\r\n## B\nx\ny\n\n\
         ## C\r\nz\r\n\r\n## D\r\nx\r\ny\r\n"
    );
}

#[test]
fn code_fences() {
    let text = "## A\n```\n## not a heading\n```\n\n## B\ntwo\n";
    let ws = Workspace::new(&[("MEMORY.md", text)]);
    let exported = ws.export();
    assert_eq!(exported.records.len(), 2);
    // An open fence would take the next sections into the record.
    for record in &exported.records {
        let reason = ws.refuse_reason(update(record, "## X\n```\nopen"));
        assert!(reason.contains("code fence"), "{reason}");
    }
    ws.refuse_reason(create("```\nopen"));
    ws.apply_one(
        update(&exported.records[0], "## A\n```\n## other\n```"),
        "MEMORY.md",
    );

    // The agent left a fence open: a new section would not be a record.
    let ws = Workspace::new(&[("MEMORY.md", "## A\n```\nopen\n")]);
    ws.refuse_reason(create("## B\ntwo"));
}

#[test]
fn text_that_one_record_cannot_hold() {
    let ws = Workspace::standard();
    let exported = ws.export();
    let record = exported.in_file("MEMORY.md")[0];
    for text in [
        "",
        "## Heading only\n",
        "no heading",
        "## One\n1\n\n## Two\n2",
    ] {
        ws.refuse_reason(update(record, text));
    }
    for text in ["", "## Heading only"] {
        ws.refuse_reason(create(text));
    }
}

/// Edits of one file in one call name the IDs from before the first write.
#[test]
fn several_edits_of_equal_sections() {
    let ws = Workspace::new(&[(
        "MEMORY.md",
        "## A\none\n\n## A\none\n\n## A\none\n\n## B\ntwo\n",
    )]);
    let before = ws.export();
    let r = &before.records;
    let outcomes = ws.apply(&[
        // The other two sections move to the occurrences 0 and 1.
        update(&r[0], "## First\n1"),
        delete(&r[1]),
        // This gives `B` the text of `A`, after the last `A`.
        update(&r[3], "## A\none"),
        update(&r[2], "## Third\n3"),
        create("## New\n4"),
    ]);
    assert!(
        outcomes
            .iter()
            .all(|o| matches!(o, Outcome::Applied { .. })),
        "{outcomes:?}"
    );
    assert_eq!(
        ws.text("MEMORY.md"),
        "## First\n1\n\n## Third\n3\n\n## A\none\n\n## New\n4\n"
    );
    // Each result shows the key that its edit had, and a hash that the export has.
    let after = ws.export().hashes();
    for (outcome, record) in outcomes.iter().zip([&r[0], &r[1], &r[3], &r[2]]) {
        let Outcome::Applied {
            target_key,
            written_hash,
            ..
        } = outcome
        else {
            unreachable!()
        };
        assert_eq!(target_key, &record.id.to_string());
        if let Some(hash) = written_hash {
            assert!(after.iter().any(|(_, h)| h == hash));
        }
    }
}

#[test]
fn edits_after_a_removed_or_refused_target() {
    let ws = Workspace::standard();
    let exported = ws.export();
    let file = "memory/curated/postgres-rls.md";
    let record = exported.in_file(file)[0];
    let outcomes = ws.apply(&[
        update(exported.in_file("MEMORY.md")[0], ""),
        delete(record),
        delete(record),
        update(record, "new"),
        update(exported.in_file("MEMORY.md")[1], "## Fact 2\nnew"),
    ]);
    assert!(matches!(outcomes[0], Outcome::Failed { .. }));
    assert!(matches!(outcomes[1], Outcome::Applied { .. }));
    assert!(matches!(outcomes[2], Outcome::AlreadyApplied { .. }));
    assert!(matches!(outcomes[3], Outcome::Failed { .. }));
    assert!(matches!(outcomes[4], Outcome::Applied { .. }));
    assert!(!ws.path.join(file).exists());
}

#[test]
fn daily_files_and_other_files_are_refused() {
    let ws = Workspace::standard();
    ws.write("notes/tracked.md", "tracked");
    ws.write(
        ".alf-include.json",
        r#"{"version":1,"files":[{"path":"notes/tracked.md"}]}"#,
    );
    let exported = ws.export();
    let daily = exported
        .records
        .iter()
        .find(|r| r.memory_type == MemoryType::Episodic)
        .unwrap();
    for edit in [update(daily, "## New\ntext"), delete(daily)] {
        let reason = ws.refuse_reason(edit);
        assert!(reason.contains("episodic"), "{reason}");
    }
    // A path is no target key.
    for key in [
        "notes/tracked.md",
        "TOOLS.md",
        "../out.md",
        "credentials/credentials.json",
    ] {
        for layer in [Layer::Memory, Layer::Identity, Layer::Principal] {
            let reason = ws.refuse_reason(update_prose(layer, key, "tracked", "new"));
            assert!(reason.contains("does not hold the target"), "{reason}");
        }
    }
}

#[test]
fn a_store_that_the_export_cannot_read_is_refused() {
    let ws = Workspace::standard();
    let exported = ws.export();
    fs::write(ws.path.join("memory/project-x.md"), b"## A\n\xff\n").unwrap();
    for edit in [
        create("## A\none"),
        update(exported.in_file("MEMORY.md")[0], "## A\none"),
    ] {
        let reason = ws.refuse_reason(edit);
        assert!(reason.contains("memory/project-x.md"), "{reason}");
    }
}

#[test]
#[cfg(unix)]
fn symbolic_links_are_refused() {
    use std::os::unix::fs::symlink;

    // The file is a link.
    let ws = Workspace::standard();
    let outside = TempDir::new().unwrap();
    for (n, name) in ["MEMORY.md", "SOUL.md", "memory/active-context.md"]
        .iter()
        .enumerate()
    {
        let real = outside.path().join(n.to_string());
        fs::rename(ws.path.join(name), &real).unwrap();
        symlink(&real, ws.path.join(name)).unwrap();
    }
    let exported = ws.export();
    let soul = &exported.prose["soul"];
    for edit in [
        update(exported.in_file("MEMORY.md")[0], "## Fact 1\nnew"),
        delete(exported.in_file("MEMORY.md")[0]),
        create("## A\none"),
        update(exported.in_file("memory/active-context.md")[0], "new"),
        delete(exported.in_file("memory/active-context.md")[0]),
        update_prose(Layer::Identity, "soul", soul, "new"),
    ] {
        let reason = ws.refuse_reason(edit);
        assert!(reason.contains("symbolic link"), "{reason}");
    }
    assert!(ws.path.join("MEMORY.md").is_symlink());

    // A link to a file that does not exist.
    fs::remove_file(ws.path.join("MEMORY.md")).unwrap();
    symlink(outside.path().join("none"), ws.path.join("MEMORY.md")).unwrap();
    ws.refuse_reason(create("## A\none"));
    assert!(!outside.path().join("none").exists());

    // The folder is a link.
    let ws = Workspace::standard();
    fs::rename(ws.path.join("memory"), outside.path().join("memory")).unwrap();
    symlink(outside.path().join("memory"), ws.path.join("memory")).unwrap();
    let exported = ws.export();
    let record = exported.in_file("memory/gating-policies.md")[0];
    for edit in [update(record, "## A\nnew"), delete(record)] {
        let reason = ws.refuse_reason(edit);
        assert!(reason.contains("symbolic link"), "{reason}");
    }
}

#[test]
#[cfg(unix)]
fn mode_is_kept_and_read_only_is_refused() {
    use std::os::unix::fs::PermissionsExt;

    let ws = Workspace::standard();
    let memory = ws.path.join("MEMORY.md");
    let exported = ws.export();
    let record = exported.in_file("MEMORY.md")[0];

    fs::set_permissions(&memory, fs::Permissions::from_mode(0o440)).unwrap();
    for edit in [
        update(record, "## A\nnew"),
        delete(record),
        create("## A\none"),
    ] {
        let reason = ws.refuse_reason(edit);
        assert!(reason.contains("read-only"), "{reason}");
    }

    fs::set_permissions(&memory, fs::Permissions::from_mode(0o600)).unwrap();
    ws.apply_one(update(record, "## A\nnew"), "MEMORY.md");
    let mode = fs::metadata(&memory).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

/// With the hint of the written hash, the edited record keeps its ID in the
/// archive, also when its heading and its text are new.
#[test]
fn edited_record_keeps_its_id() {
    let ws = Workspace::standard();
    let before = ws.export();
    let record = before.in_file("MEMORY.md")[0];
    let Outcome::Applied { written_hash, .. } =
        ws.apply_one(update(record, "## Other\nnew text"), "MEMORY.md")
    else {
        unreachable!()
    };
    let hint = UpdateHint {
        id: record.id,
        written_hash: written_hash.unwrap(),
    };
    let out = reconcile_with_hints(&before.records, ws.export().records, &[hint]);
    let kept = out.records.iter().find(|r| r.id == record.id).unwrap();
    assert_eq!(kept.content.trim_end(), "## Other\nnew text");
    assert_eq!((out.stats.created, out.stats.deleted), (0, 0));
}
