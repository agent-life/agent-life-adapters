//! Apply approved edits to a live OpenClaw workspace (specification
//! Section 6.5).
//!
//! | Target | Write |
//! |---|---|
//! | Section of `MEMORY.md`, `memory/gating-policies.md`, `memory/project-*.md` | Replace or remove the section |
//! | Other memory record: one file | Replace or remove the file |
//! | New memory record | New section at the end of `MEMORY.md` |
//! | Daily file | None: the edit fails |
//! | Identity blocks and the user profile | Replace the file |

use std::fs;
use std::path::Path;

use anyhow::{bail, Context, Result};
use chrono::{NaiveDate, Utc};
use uuid::Uuid;

use alf_core::chunk::{dispatch, ChunkingStrategy, MarkdownSection};
use alf_core::curation::files::{check_target, remove_if_unchanged, replace_if_unchanged};
use alf_core::curation::markdown;
use alf_core::{content_hash, Edit, EditResult, Layer, MemoryType, Operation, Outcome};

use crate::memory_parser::{read_memory_files, record_ids, split_file, SOURCE_HANDLERS};

/// The file that gets each new memory record.
const CREATE_TARGET: &str = "MEMORY.md";

/// Apply `edits` in order. Returns one result for each edit.
pub(crate) fn apply_edits(workspace: &Path, agent_id: Uuid, edits: &[Edit]) -> Vec<EditResult> {
    let mut store = match Store::read(workspace, agent_id) {
        Ok(store) => store,
        Err(e) => {
            let reason = format!("alf cannot read the workspace: {e:#}");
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

/// One file of the workspace that holds targets.
struct StoreFile {
    layer: Layer,
    /// Relative to the workspace.
    path: String,
    text: String,
    chunking: ChunkingStrategy,
    episodic: bool,
    /// The target key of each record, in file order. A write can change the ID
    /// of this record and of equal sections, but an edit names the ID from
    /// before the first write. So the keys keep their values.
    keys: Vec<String>,
}

impl StoreFile {
    fn records(&self) -> Vec<MarkdownSection> {
        split_file(self.chunking, &self.text)
    }
}

/// The files of the workspace as the export reads them.
struct Store<'a> {
    workspace: &'a Path,
    agent_id: Uuid,
    files: Vec<StoreFile>,
}

impl<'a> Store<'a> {
    fn read(workspace: &'a Path, agent_id: Uuid) -> Result<Self> {
        if !workspace.is_dir() {
            bail!("the directory {} does not exist", workspace.display());
        }
        let mut files = Vec::new();
        for (path, text, _) in read_memory_files(workspace)? {
            let Some(handler) = dispatch(SOURCE_HANDLERS, &path) else {
                continue;
            };
            let ids = record_ids(agent_id, &path, &split_file(handler.chunking, &text));
            files.push(StoreFile {
                layer: Layer::Memory,
                path,
                text,
                chunking: handler.chunking,
                episodic: handler.memory_type == MemoryType::Episodic,
                keys: ids.iter().map(Uuid::to_string).collect(),
            });
        }

        let principal = alf_core::ids::principal_id(agent_id, "human").to_string();
        for (layer, key, path) in [
            (Layer::Identity, "soul", "SOUL.md"),
            (Layer::Identity, "identity_profile", "IDENTITY.md"),
            (Layer::Identity, "operating_instructions", "AGENTS.md"),
            (Layer::Principal, principal.as_str(), "USER.md"),
        ] {
            let file = workspace.join(path);
            if !file.is_file() {
                continue;
            }
            let text =
                fs::read_to_string(&file).with_context(|| format!("Failed to read {path}"))?;
            // The export reads a blank file as no block.
            if text.trim().is_empty() {
                continue;
            }
            files.push(StoreFile {
                layer,
                path: path.to_string(),
                text,
                chunking: ChunkingStrategy::OneRecordPerFile,
                episodic: false,
                keys: vec![key.to_string()],
            });
        }
        Ok(Self {
            workspace,
            agent_id,
            files,
        })
    }

    fn apply(&mut self, edit: &Edit) -> Result<Outcome> {
        if edit.layer != Layer::Memory && edit.operation != Operation::Update {
            bail!("the layers identity and principal accept only an update");
        }
        if edit.operation == Operation::Create {
            return self.create(edit);
        }

        let key = edit
            .target_key
            .as_deref()
            .context("the edit names no target")?;
        let found = self.files.iter().enumerate().find_map(|(f, file)| {
            let index = file.keys.iter().position(|k| k == key)?;
            (file.layer == edit.layer).then_some((f, index))
        });
        let Some((f, index)) = found else {
            if edit.operation == Operation::Delete {
                return Ok(Outcome::AlreadyApplied {
                    target_key: key.to_string(),
                    written_hash: None,
                });
            }
            bail!("the workspace does not hold the target of the edit ({key})");
        };

        let file = &self.files[f];
        if file.episodic {
            bail!(
                "{} is a daily file: alf does not change episodic records",
                file.path
            );
        }
        check_target(self.workspace, &file.path)?;
        let current_hash = content_hash(&file.records()[index].content);
        let by_heading = matches!(file.chunking, ChunkingStrategy::SplitByHeading { .. });

        // The text of the file after the write, and the hash of the record in it.
        // No text: the write removes the file.
        let (new_text, written_hash) = if edit.operation == Operation::Update {
            let content = new_content(edit)?;
            let stored = match by_heading {
                true => markdown::as_stored(content),
                false => content.to_string(),
            };
            let written_hash = content_hash(&stored);
            if written_hash == current_hash {
                return Ok(Outcome::AlreadyApplied {
                    target_key: key.to_string(),
                    written_hash: Some(written_hash),
                });
            }
            if edit.base_hash.as_ref() != Some(&current_hash) {
                return Ok(Outcome::NeedsReview { current_hash });
            }
            let text = if by_heading {
                markdown::replace_section(&file.text, index, content, |t| {
                    split_file(file.chunking, t)
                })?
            } else {
                markdown::replace_text(&file.text, content)
            };
            (Some(text), Some(written_hash))
        } else {
            if edit.base_hash.as_ref() != Some(&current_hash) {
                return Ok(Outcome::NeedsReview { current_hash });
            }
            let text = match by_heading {
                true => Some(markdown::remove_section(&file.text, index, |t| {
                    split_file(file.chunking, t)
                })?),
                false => None,
            };
            (text, None)
        };

        let written = match &new_text {
            Some(text) => replace_if_unchanged(self.workspace, &file.path, Some(&file.text), text)?,
            None => remove_if_unchanged(self.workspace, &file.path, &file.text)?,
        };
        if !written {
            return Ok(changed_by_agent(&file.path));
        }
        let wrote = vec![self.workspace.join(&file.path)];

        let file = &mut self.files[f];
        if edit.operation == Operation::Delete {
            file.keys.remove(index);
        }
        // A removed file has no keys left, so nothing finds it again.
        file.text = new_text.unwrap_or_default();
        Ok(Outcome::Applied {
            target_key: key.to_string(),
            written_hash,
            wrote,
        })
    }

    /// Add a section at the end of [`CREATE_TARGET`].
    fn create(&mut self, edit: &Edit) -> Result<Outcome> {
        let content = new_content(edit)?;
        check_target(self.workspace, CREATE_TARGET)?;

        let found = self.files.iter().position(|f| f.path == CREATE_TARGET);
        let chunking = dispatch(SOURCE_HANDLERS, CREATE_TARGET)
            .context("no source handler for MEMORY.md")?
            .chunking;
        let current = found.map(|f| self.files[f].text.as_str());

        let records = split_file(chunking, current.unwrap_or_default());
        let wanted = content_hash(&markdown::as_stored(content));
        if let Some(index) = records.iter().position(|r| {
            content_hash(&r.content) == wanted
                || note_body(&r.content).is_some_and(|body| content_hash(body) == wanted)
        }) {
            return Ok(Outcome::AlreadyApplied {
                target_key: record_ids(self.agent_id, CREATE_TARGET, &records)[index].to_string(),
                written_hash: Some(content_hash(&records[index].content)),
            });
        }

        let section = if content.starts_with("## ") {
            content.to_string()
        } else {
            format!("{NOTE_HEADING}{}\n{content}", Utc::now().date_naive())
        };
        let text = markdown::add_section(current.unwrap_or_default(), &section, |t| {
            split_file(chunking, t)
        })?;
        if !replace_if_unchanged(self.workspace, CREATE_TARGET, current, &text)? {
            return Ok(changed_by_agent(CREATE_TARGET));
        }

        // `add_section` checked that the new section is the last record.
        let records = split_file(chunking, &text);
        let key = record_ids(self.agent_id, CREATE_TARGET, &records)[records.len() - 1].to_string();
        let written_hash = content_hash(&records[records.len() - 1].content);
        match found {
            Some(f) => {
                self.files[f].text = text;
                self.files[f].keys.push(key.clone());
            }
            None => self.files.push(StoreFile {
                layer: Layer::Memory,
                path: CREATE_TARGET.to_string(),
                text,
                chunking,
                episodic: false,
                keys: vec![key.clone()],
            }),
        }
        Ok(Outcome::Applied {
            target_key: key,
            written_hash: Some(written_hash),
            wrote: vec![self.workspace.join(CREATE_TARGET)],
        })
    }
}

/// The heading of a new record whose text has none. The date follows.
const NOTE_HEADING: &str = "## Note ";

/// The text below a heading that [`Store::create`] added. A retry on a later day
/// finds its record with it.
fn note_body(section: &str) -> Option<&str> {
    let (heading, body) = section.split_once('\n')?;
    let date = heading.strip_prefix(NOTE_HEADING)?;
    NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()?;
    Some(body)
}

fn new_content(edit: &Edit) -> Result<&str> {
    let content = edit.content.as_deref().unwrap_or_default();
    if content.trim().is_empty() {
        bail!("the edit has no text");
    }
    Ok(content)
}

fn changed_by_agent(path: &str) -> Outcome {
    Outcome::Deferred {
        reason: format!("{path} changed while alf applied the edits"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// The agent writes a file after alf read it and before alf writes it.
    #[test]
    fn a_change_of_the_agent_defers_the_edit() {
        let dir = TempDir::new().unwrap();
        let memory = dir.path().join("MEMORY.md");
        fs::write(&memory, "## A\none\n").unwrap();
        fs::write(dir.path().join("SOUL.md"), "soul").unwrap();
        let mut store = Store::read(dir.path(), Uuid::nil()).unwrap();
        let key = store.files[0].keys[0].clone();
        let edit = |operation, content: Option<&str>| Edit {
            id: Uuid::nil(),
            layer: Layer::Memory,
            operation,
            target_key: (operation != Operation::Create).then(|| key.clone()),
            content: content.map(str::to_string),
            content_hash: content.map(content_hash),
            base_hash: Some(content_hash("## A\none")),
            note_for: None,
        };

        fs::write(&memory, "## A\none\n\n## Agent\nnew\n").unwrap();
        for edit in [
            edit(Operation::Update, Some("## A\ntwo")),
            edit(Operation::Delete, None),
            edit(Operation::Create, Some("## B\ntwo")),
        ] {
            let outcome = store.apply(&edit).unwrap();
            assert!(matches!(outcome, Outcome::Deferred { .. }), "{outcome:?}");
        }
        assert_eq!(
            fs::read_to_string(&memory).unwrap(),
            "## A\none\n\n## Agent\nnew\n"
        );
    }
}
