//! Apply approved edits to a live Hermes home (specification Section 6.5).
//!
//! | Target | Write |
//! |---|---|
//! | Entry of `memories/MEMORY.md` | Replace or remove the entry |
//! | New memory record | New entry at the end of `memories/MEMORY.md` |
//! | Session of `state.db` | None: the edit fails |
//! | Identity block `soul` | Replace `SOUL.md` |
//! | Other identity blocks | None: Hermes has no file for them |
//! | User profile | Replace `memories/USER.md` |
//!
//! The rules of Hermes for its memory files are in `tools/memory_tool.py`
//! (Hermes v2026.6.19):
//!
//! - The separator is U+00A7 on a line of its own (`ENTRY_DELIMITER`).
//! - A limit counts the characters of the distinct entries and of the separators
//!   between them (`_char_count`).
//! - Hermes reads the file again before each write, under a lock (`_file_lock`,
//!   `_reload_target`). So a session does not overwrite an edit. Its prompt shows
//!   the edit when Hermes loads the memory again, for example in the next session.
//! - Hermes refuses its own writes to a file that it would not write back
//!   unchanged (`_detect_external_drift`).

use std::fs::{self, File, OpenOptions};
use std::ops::Range;
use std::path::Path;

use anyhow::{bail, Context, Result};
use fs2::FileExt;
use uuid::Uuid;

use alf_core::curation::files::{check_target, replace_if_unchanged};
use alf_core::curation::markdown::{as_stored, replace_text};
use alf_core::{content_hash, Edit, EditResult, Layer, Operation, Outcome};

use crate::config_parser::char_limits;
use crate::curated_parser::{record_ids, split_entries};
use crate::export::load_config;
use crate::session_extractor::extract_sessions;

const MEMORY: &str = "memories/MEMORY.md";
const USER: &str = "memories/USER.md";
const SOUL: &str = "SOUL.md";

/// The character that separates entries.
const MARK: char = '\u{a7}';
const SEPARATOR: &str = "\n\u{a7}\n";

/// Apply `edits` in order. Returns one result for each edit.
pub(crate) fn apply_edits(home: &Path, agent_id: Uuid, edits: &[Edit]) -> Vec<EditResult> {
    let mut store = match Store::read(home, agent_id) {
        Ok(store) => store,
        Err(e) => {
            let reason = format!("alf cannot read the Hermes home: {e:#}");
            return edits
                .iter()
                .map(|edit| EditResult::failed(edit.id, reason.clone()))
                .collect();
        }
    };
    edits
        .iter()
        .map(|edit| match store.apply(edit) {
            Ok(outcome) => EditResult {
                edit_id: edit.id,
                outcome,
            },
            Err(e) => EditResult::failed(edit.id, format!("{e:#}")),
        })
        .collect()
}

/// A size limit of Hermes and its key in `config.yaml`.
struct Limit {
    key: &'static str,
    chars: u64,
}

struct Store<'a> {
    home: &'a Path,
    agent_id: Uuid,
    memory_limit: Limit,
    user_limit: Limit,
    /// The text of [`MEMORY`], or `None` when the file does not exist.
    memory: Option<String>,
    /// The target key of each record of [`MEMORY`], in file order. A write can
    /// change the ID of this record and of equal entries, but an edit names the
    /// ID from before the first write. So the keys keep their values.
    keys: Vec<String>,
}

impl<'a> Store<'a> {
    fn read(home: &'a Path, agent_id: Uuid) -> Result<Self> {
        if !home.is_dir() {
            bail!("the directory {} does not exist", home.display());
        }
        let (memory_chars, user_chars) = char_limits(&load_config(home)?);
        let memory = read_file(home, MEMORY)?;
        let ids = record_ids(&split_entries(memory.as_deref().unwrap_or_default()));
        Ok(Self {
            home,
            agent_id,
            memory_limit: Limit {
                key: "memory.memory_char_limit",
                chars: memory_chars,
            },
            user_limit: Limit {
                key: "memory.user_char_limit",
                chars: user_chars,
            },
            memory,
            keys: ids.iter().map(Uuid::to_string).collect(),
        })
    }

    fn apply(&mut self, edit: &Edit) -> Result<Outcome> {
        match (edit.layer, edit.operation) {
            (Layer::Memory, Operation::Create) => self.create(edit),
            (Layer::Memory, _) => self.change_entry(edit),
            (_, Operation::Update) => self.replace_file(edit),
            _ => bail!("the layers identity and principal accept only an update"),
        }
    }

    /// Replace or remove one entry of [`MEMORY`].
    fn change_entry(&mut self, edit: &Edit) -> Result<Outcome> {
        let key = target_key(edit)?;
        let Some(index) = self.keys.iter().position(|k| k == key) else {
            if self.is_session(key)? {
                bail!("the target is a session of state.db: alf does not change episodic records");
            }
            if edit.operation == Operation::Delete {
                return Ok(Outcome::AlreadyApplied {
                    target_key: key.to_string(),
                    written_hash: None,
                });
            }
            bail!("{}", gone(key));
        };
        check_target(self.home, MEMORY)?;
        let text = self.memory.as_deref().unwrap_or_default();
        let mut expected = split_entries(text);
        let current_hash = content_hash(&expected[index]);

        let new = match edit.operation {
            Operation::Update => Some(new_entry(edit)?),
            _ => None,
        };
        // Hermes reads each line end as a line feed.
        if new.as_ref() == Some(&as_stored(&expected[index])) {
            return Ok(Outcome::AlreadyApplied {
                target_key: key.to_string(),
                written_hash: Some(current_hash),
            });
        }
        if edit.base_hash.as_ref() != Some(&current_hash) {
            return Ok(Outcome::NeedsReview { current_hash });
        }

        let entries = hermes_entries(text);
        let at = entry_of_record(text, &entries, index).context(
            "the target is only a part of an entry of memories/MEMORY.md. Hermes separates \
             entries only with U+00A7 on a line of its own. Change this entry on the agent",
        )?;
        let mut expected_entries = slices(text, &entries);
        let entry = entries[at].clone();
        let result = match &new {
            Some(new) => {
                expected[index] = new.clone();
                expected_entries[at] = new;
                [&text[..entry.start], new, &text[entry.end..]].concat()
            }
            None => {
                expected.remove(index);
                expected_entries.remove(at);
                // One separator goes with the entry.
                let removed = if let Some(next) = entries.get(at + 1) {
                    entry.start..next.start
                } else if at > 0 {
                    entries[at - 1].end..entry.end
                } else {
                    entry
                };
                [&text[..removed.start], &text[removed.end..]].concat()
            }
        };
        check_result(&result, &expected, &expected_entries)?;
        if new.is_some() {
            check_limit(MEMORY, text, &result, &self.memory_limit)?;
        }

        if let Some(deferred) = self.write(MEMORY, Some(text), &result)? {
            return Ok(deferred);
        }
        self.memory = Some(result);
        if new.is_none() {
            self.keys.remove(index);
        }
        Ok(Outcome::Applied {
            target_key: key.to_string(),
            written_hash: new.map(|new| content_hash(&new)),
            wrote: vec![self.home.join(MEMORY)],
        })
    }

    /// Add an entry at the end of [`MEMORY`].
    fn create(&mut self, edit: &Edit) -> Result<Outcome> {
        let new = new_entry(edit)?;
        check_target(self.home, MEMORY)?;
        let text = self.memory.as_deref().unwrap_or_default();
        let mut expected = split_entries(text);
        if let Some(index) = expected.iter().position(|e| as_stored(e) == new) {
            return Ok(Outcome::AlreadyApplied {
                target_key: record_ids(&expected)[index].to_string(),
                written_hash: Some(content_hash(&expected[index])),
            });
        }

        let entries = hermes_entries(text);
        let mut expected_entries = slices(text, &entries);
        let result = match entries.last() {
            Some(last) => [&text[..last.end], SEPARATOR, &new, &text[last.end..]].concat(),
            None => format!("{text}{new}"),
        };
        expected.push(new.clone());
        expected_entries.push(&new);
        check_result(&result, &expected, &expected_entries)?;
        check_limit(MEMORY, text, &result, &self.memory_limit)?;

        if let Some(deferred) = self.write(MEMORY, self.memory.as_deref(), &result)? {
            return Ok(deferred);
        }
        // `check_result` checked that the new entry is the last record.
        let key = record_ids(&expected)[expected.len() - 1].to_string();
        self.memory = Some(result);
        self.keys.push(key.clone());
        Ok(Outcome::Applied {
            target_key: key,
            written_hash: Some(content_hash(&new)),
            wrote: vec![self.home.join(MEMORY)],
        })
    }

    /// Replace [`SOUL`] or [`USER`].
    fn replace_file(&self, edit: &Edit) -> Result<Outcome> {
        let key = target_key(edit)?;
        let principal = alf_core::ids::principal_id(self.agent_id, "human").to_string();
        let path = match edit.layer {
            Layer::Identity if key == "soul" => SOUL,
            Layer::Identity if ["operating_instructions", "identity_profile"].contains(&key) => {
                bail!("Hermes has no file for this block ({key})")
            }
            Layer::Principal if key == principal => USER,
            _ => bail!("{}", gone(key)),
        };
        check_target(self.home, path)?;
        // The export reads a blank file as no block.
        let text = read_file(self.home, path)?
            .filter(|text| !text.trim().is_empty())
            .with_context(|| gone(key))?;
        let content = new_content(edit)?;

        let current_hash = content_hash(&text);
        let written_hash = content_hash(content);
        if written_hash == current_hash {
            return Ok(Outcome::AlreadyApplied {
                target_key: key.to_string(),
                written_hash: Some(written_hash),
            });
        }
        if edit.base_hash.as_ref() != Some(&current_hash) {
            return Ok(Outcome::NeedsReview { current_hash });
        }

        let result = replace_text(&text, content);
        if path == USER {
            check_round_trip(&result)?;
            check_limit(USER, &text, &result, &self.user_limit)?;
        }
        if let Some(deferred) = self.write(path, Some(&text), &result)? {
            return Ok(deferred);
        }
        Ok(Outcome::Applied {
            target_key: key.to_string(),
            written_hash: Some(written_hash),
            wrote: vec![self.home.join(path)],
        })
    }

    /// Write `new`, or return why the edit must wait.
    fn write(&self, path: &str, current: Option<&str>, new: &str) -> Result<Option<Outcome>> {
        let deferred = |reason| Ok(Some(Outcome::Deferred { reason }));
        // Hermes takes no lock for `SOUL.md`.
        let _lock = if path == SOUL {
            None
        } else {
            match self.lock(path)? {
                Some(lock) => Some(lock),
                None => return deferred(format!("Hermes writes {path} at this moment")),
            }
        };
        if !replace_if_unchanged(self.home, path, current, new)? {
            return deferred(format!("{path} changed while alf applied the edits"));
        }
        Ok(None)
    }

    /// The lock that Hermes holds while it reads and writes the file: `flock` on
    /// `<file>.lock`. The lock ends with the returned file. `None`: Hermes holds
    /// it. Like Hermes, alf does not remove the lock file.
    fn lock(&self, path: &str) -> Result<Option<File>> {
        let name = format!("{path}.lock");
        check_target(self.home, &name)?;
        let lock = self.home.join(&name);
        let open = || {
            fs::create_dir_all(self.home.join("memories"))?;
            OpenOptions::new().create(true).append(true).open(&lock)
        };
        let file = open().with_context(|| format!("cannot open {name}"))?;
        match file.try_lock_exclusive() {
            Ok(()) => Ok(Some(file)),
            Err(e) if e.raw_os_error() == fs2::lock_contended_error().raw_os_error() => Ok(None),
            Err(e) => Err(e).with_context(|| format!("cannot lock {name}")),
        }
    }

    /// Whether the export reads a session of `state.db` as the record `key`.
    fn is_session(&self, key: &str) -> Result<bool> {
        let db = self.home.join("state.db");
        if !db.is_file() {
            return Ok(false);
        }
        let sessions = extract_sessions(&db, self.agent_id, None)?;
        Ok(sessions.records.iter().any(|r| r.id.to_string() == key))
    }
}

fn read_file(home: &Path, path: &str) -> Result<Option<String>> {
    let file = home.join(path);
    if !file.is_file() {
        return Ok(None);
    }
    let text = fs::read_to_string(&file).with_context(|| format!("Failed to read {path}"))?;
    Ok(Some(text))
}

/// The entries that Hermes reads (`_read_file`): the text between separators,
/// without the white space around it. Python reads each line end as a line feed.
fn hermes_entries(text: &str) -> Vec<Range<usize>> {
    let is_line_end = |c: char| c == '\n' || c == '\r';
    let mut parts = Vec::new();
    let mut start = 0;
    for (at, mark) in text.match_indices(MARK) {
        let after = &text[at + mark.len()..];
        // A line end belongs to one separator only.
        if text[start..at].ends_with(is_line_end) && after.starts_with(is_line_end) {
            parts.push(start..at);
            let line_end = if after.starts_with("\r\n") { 2 } else { 1 };
            start = at + mark.len() + line_end;
        }
    }
    parts.push(start..text.len());
    parts
        .into_iter()
        .map(|part| {
            let entry = &text[part.clone()];
            let start = part.start + entry.len() - entry.trim_start().len();
            start..start + entry.trim().len()
        })
        .filter(|entry| !entry.is_empty())
        .collect()
}

fn slices<'t>(text: &'t str, entries: &[Range<usize>]) -> Vec<&'t str> {
    entries.iter().map(|e| &text[e.clone()]).collect()
}

/// The entry of Hermes that holds exactly the record `index` of the export. The
/// export also splits at a U+00A7 inside a line, and at level-2 headings when
/// the file has no U+00A7. `None`: the record is only a part of an entry.
fn entry_of_record(text: &str, entries: &[Range<usize>], index: usize) -> Option<usize> {
    let mut first = 0;
    for (at, entry) in entries.iter().enumerate() {
        let entry = &text[entry.clone()];
        let records = if text.contains(MARK) {
            entry.split(MARK).filter(|e| !e.trim().is_empty()).count()
        } else {
            split_entries(entry).len()
        };
        if index < first + records {
            return (records == 1 && !entry.contains(MARK)).then_some(at);
        }
        first += records;
    }
    None
}

/// Fails when the export or Hermes does not read the entries that the edit must
/// give.
fn check_result(result: &str, expected: &[String], expected_entries: &[&str]) -> Result<()> {
    if split_entries(result) != expected
        || slices(result, &hermes_entries(result)) != expected_entries
    {
        bail!(
            "the edit would change how alf reads the entries of {MEMORY}. When the file has only \
             one entry, the entry cannot have more than one level-2 heading (`## `). Each \
             separator (U+00A7) must be on a line of its own"
        );
    }
    Ok(())
}

/// Fails when Hermes would not write `text` back unchanged: it then refuses each
/// later write of the agent to this file.
fn check_round_trip(text: &str) -> Result<()> {
    let entries = hermes_entries(text);
    if as_stored(text.trim()) != as_stored(&slices(text, &entries).join(SEPARATOR)) {
        bail!(
            "Hermes could not change this text later. Remove the blank lines before and after \
             each separator (a line with only U+00A7), and each separator with no text after it"
        );
    }
    Ok(())
}

/// Fails when `new` is over the limit. A text that is shorter than `old` passes,
/// so a file that is already over the limit can become smaller.
fn check_limit(path: &str, old: &str, new: &str, limit: &Limit) -> Result<()> {
    let count = char_count(new);
    if count > limit.chars && count >= char_count(old) {
        bail!(
            "{path} would have {count} characters. The limit of Hermes is {} ({})",
            limit.chars,
            limit.key
        );
    }
    Ok(())
}

/// The size of a memory file as Hermes counts it: the characters of the distinct
/// entries, and one separator between two entries.
fn char_count(text: &str) -> u64 {
    let mut entries: Vec<String> = Vec::new();
    for entry in slices(text, &hermes_entries(text)) {
        let entry = as_stored(entry);
        if !entries.contains(&entry) {
            entries.push(entry);
        }
    }
    entries.join(SEPARATOR).chars().count() as u64
}

fn target_key(edit: &Edit) -> Result<&str> {
    edit.target_key
        .as_deref()
        .context("the edit names no target")
}

fn gone(key: &str) -> String {
    format!("the Hermes home does not hold the target of the edit ({key})")
}

fn new_content(edit: &Edit) -> Result<&str> {
    let content = edit.content.as_deref().unwrap_or_default();
    if content.trim().is_empty() {
        bail!("the edit has no text");
    }
    Ok(content)
}

/// The text of the edit as an entry: Hermes keeps no white space around it.
fn new_entry(edit: &Edit) -> Result<String> {
    let content = as_stored(new_content(edit)?.trim());
    if content.contains(MARK) {
        bail!("the new text has the character U+00A7, which separates the entries of Hermes");
    }
    Ok(content)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn edit(operation: Operation, key: Option<&str>, content: Option<&str>) -> Edit {
        Edit {
            id: Uuid::nil(),
            layer: Layer::Memory,
            operation,
            target_key: key.map(str::to_string),
            content: content.map(str::to_string),
            content_hash: content.map(content_hash),
            base_hash: Some(content_hash("one")),
            note_for: None,
        }
    }

    /// The agent writes the file after alf read it and before alf writes it.
    #[test]
    fn a_change_of_the_agent_defers_the_edit() {
        let dir = TempDir::new().unwrap();
        let memory = dir.path().join(MEMORY);
        fs::create_dir(dir.path().join("memories")).unwrap();
        fs::write(&memory, "one\n§\ntwo").unwrap();
        let mut store = Store::read(dir.path(), Uuid::nil()).unwrap();
        let key = store.keys[0].clone();

        fs::write(&memory, "one\n§\ntwo\n§\nagent").unwrap();
        for edit in [
            edit(Operation::Update, Some(&key), Some("new")),
            edit(Operation::Delete, Some(&key), None),
            edit(Operation::Create, None, Some("new")),
        ] {
            let outcome = store.apply(&edit).unwrap();
            assert!(matches!(outcome, Outcome::Deferred { .. }), "{outcome:?}");
        }
        assert_eq!(
            fs::read_to_string(&memory).unwrap(),
            "one\n§\ntwo\n§\nagent"
        );
    }

    /// The expected values are from `MemoryStore` of Hermes v2026.6.19.
    #[test]
    fn entries_and_size_as_hermes_reads_them() {
        for (text, entries, count) in [
            ("", vec![], 0),
            (" \n", vec![], 0),
            ("§", vec!["§"], 1),
            ("one", vec!["one"], 3),
            ("\n one \n§\n\ntwo\n", vec!["one", "two"], 9),
            ("one\r\n§\r\ntwo\r\nü", vec!["one", "two\r\nü"], 11),
            ("one § 4\n§ two", vec!["one § 4\n§ two"], 13),
            ("one\n§\n§\ntwo", vec!["one", "§\ntwo"], 11),
            ("one\r\n§\r\n§\r\ntwo", vec!["one", "§\r\ntwo"], 11),
            ("one\n§\n\n§\ntwo\n§\n", vec!["one", "two"], 9),
            ("one\n§\none\n§\ntwo", vec!["one", "one", "two"], 9),
            ("\u{feff}one\n§\ntwo\n§", vec!["\u{feff}one", "two\n§"], 12),
        ] {
            assert_eq!(slices(text, &hermes_entries(text)), entries, "{text:?}");
            assert_eq!(char_count(text), count, "{text:?}");
        }
    }

    #[test]
    fn texts_that_hermes_writes_back() {
        for text in [
            "one",
            "\n\n## A\r\n\r\none § 4\r\n§\r\ntwo\r\n",
            "one\n§\none",
        ] {
            check_round_trip(text).unwrap();
        }
        for text in [
            "one\n\n§\ntwo",
            "one\n§\n two",
            "one\n§\n",
            "one\n§\n\n§\ntwo",
        ] {
            check_round_trip(text).unwrap_err();
        }
    }
}
