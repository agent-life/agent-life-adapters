//! Apply approved edits to a live generic workspace (specification
//! Section 6.5). The map file names the stores.
//!
//! | Target | Write |
//! |---|---|
//! | Record of a `by_heading` source | Replace or remove the section |
//! | Record of a `per_file` source | Replace or remove the file |
//! | Record of a `sqlite_rows` source | Update or delete the row, see [`crate::row_edits`] |
//! | New memory record | New section, file, or row of the source with `create_target` |
//! | Record of an episodic source | None: the edit fails |
//! | Identity block `identity_profile` | Replace the `identity_file` |
//! | Other identity blocks and principals | None: the map has no file for them |

use std::path::Path;

use anyhow::{bail, Context, Result};
use ignore::gitignore::Gitignore;
use uuid::Uuid;

use alf_core::curation::files::{check_target, remove_if_unchanged, replace_if_unchanged};
use alf_core::curation::markdown;
use alf_core::{content_hash, Edit, EditResult, Layer, MemoryType, Operation, Outcome};

use crate::export::{
    is_alfignored, is_sidecar, load_alfignore, parse_memory_type, read_raw_capped, record_ids,
    safe_map_file, source_of, split_file, workspace_files,
};
use crate::map::{ChunkingMode, MemoryMap, MemorySourceSpec, MAP_FILE};
use crate::row_edits::{is_busy, Database};

/// Apply `edits` in order. Returns one result for each edit.
pub(crate) fn apply_edits(workspace: &Path, agent_id: Uuid, edits: &[Edit]) -> Vec<EditResult> {
    let store = read_map(workspace).and_then(|map| Store::read(workspace, agent_id, map));
    let mut store = match store {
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
            Err(e) if is_busy(&e) => EditResult {
                edit_id: edit.id,
                outcome: Outcome::Deferred {
                    reason: format!("{e:#}"),
                },
            },
            Err(e) => EditResult::failed(edit.id, format!("{e:#}")),
        })
        .collect()
}

fn read_map(workspace: &Path) -> Result<MemoryMap> {
    let map = MemoryMap::load(&workspace.join(MAP_FILE))?;
    map.validate()?;
    Ok(map)
}

/// One text file of the workspace that holds targets.
struct StoreFile {
    /// The memory source of the file. `None` for the identity file.
    source: Option<usize>,
    /// Relative to the workspace.
    path: String,
    text: String,
    chunking: ChunkingMode,
    /// Why alf must not change this file.
    refusal: Option<String>,
    /// The target key of each record, in file order. A write can change the ID
    /// of this record and of equal sections, but an edit names the ID from
    /// before the first write. So the keys keep their values.
    keys: Vec<String>,
}

/// The stores of the workspace as the export reads them.
struct Store<'a> {
    workspace: &'a Path,
    agent_id: Uuid,
    map: MemoryMap,
    ignored: Gitignore,
    files: Vec<StoreFile>,
    databases: Vec<Database>,
}

impl<'a> Store<'a> {
    fn read(workspace: &'a Path, agent_id: Uuid, map: MemoryMap) -> Result<Self> {
        let identity = match &map.identity_file {
            Some(path) => safe_map_file(workspace, path)?,
            None => None,
        };

        let (ignored, _) = load_alfignore(workspace);
        let mut files = Vec::new();
        let mut databases = Vec::new();
        let mut identity_refusal = None;
        for (path, absolute) in workspace_files(workspace) {
            let Some(source) = source_of(&map, &path) else {
                continue;
            };
            if is_alfignored(&ignored, &path) {
                continue;
            }
            let src = &map.memory_sources[source];
            if src.chunking.is_sqlite() {
                if !is_sidecar(workspace, src, &path) {
                    databases.push(Database::new(workspace, agent_id, src, path)?);
                }
                continue;
            }
            // The export gives no records for a file that is not UTF-8.
            let Ok(text) = String::from_utf8(read_raw_capped(&absolute, &path)?) else {
                continue;
            };
            let mut refusal = refusal_of(src);
            // One file can be the identity file and a memory source.
            if identity.is_some() && absolute.canonicalize().ok() == identity {
                identity_refusal = refusal.clone();
                refusal = refusal.or(Some(format!(
                    "{path} is also the identity_file of {MAP_FILE}: edit the identity block"
                )));
            }
            let ids = record_ids(agent_id, &path, &split_file(src.chunking, &text));
            files.push(StoreFile {
                source: Some(source),
                path,
                text,
                chunking: src.chunking,
                refusal,
                keys: ids.iter().map(Uuid::to_string).collect(),
            });
        }

        if let (Some(path), Some(absolute)) = (&map.identity_file, &identity) {
            let text = std::fs::read_to_string(absolute)
                .with_context(|| format!("reading identity {path}"))?;
            // The export reads a blank file as no block.
            if !text.trim().is_empty() {
                files.push(StoreFile {
                    source: None,
                    path: path.clone(),
                    text,
                    chunking: ChunkingMode::PerFile,
                    refusal: identity_refusal,
                    keys: vec![IDENTITY_KEY.to_string()],
                });
            }
        }
        Ok(Self {
            workspace,
            agent_id,
            map,
            ignored,
            files,
            databases,
        })
    }

    fn apply(&mut self, edit: &Edit) -> Result<Outcome> {
        if edit.layer == Layer::Principal {
            bail!("the generic runtime maps no principals");
        }
        if edit.layer == Layer::Identity && edit.operation != Operation::Update {
            bail!("the layer identity accepts only an update");
        }
        if edit.operation == Operation::Create {
            return self.create(edit);
        }

        let key = edit
            .target_key
            .as_deref()
            .context("the edit names no target")?;
        if edit.layer == Layer::Identity {
            if ["soul", "operating_instructions"].contains(&key) {
                bail!("the generic runtime maps no file for this block ({key})");
            }
            if key == IDENTITY_KEY && self.map.identity_file.is_none() {
                bail!("{MAP_FILE} has no identity_file, so there is no file for this block");
            }
        }
        let found = self.files.iter().enumerate().find_map(|(f, file)| {
            let index = file.keys.iter().position(|k| k == key)?;
            (file.source.is_none() == (edit.layer == Layer::Identity)).then_some((f, index))
        });
        if let Some((f, index)) = found {
            return self.change_text(edit, key, f, index);
        }
        if edit.layer == Layer::Memory {
            for database in &mut self.databases {
                if let Some(outcome) = database.change(edit, key)? {
                    return Ok(outcome);
                }
            }
        }
        if edit.operation == Operation::Delete {
            return Ok(Outcome::AlreadyApplied {
                target_key: key.to_string(),
                written_hash: None,
            });
        }
        bail!("the workspace does not hold the target of the edit ({key})");
    }

    /// Replace or remove record `index` of file `f`.
    fn change_text(&mut self, edit: &Edit, key: &str, f: usize, index: usize) -> Result<Outcome> {
        let file = &self.files[f];
        if let Some(refusal) = &file.refusal {
            bail!("{refusal}");
        }
        check_target(self.workspace, &file.path)?;
        let split = |text: &str| split_file(file.chunking, text);
        let by_heading = file.chunking == ChunkingMode::ByHeading;
        let new = match edit.operation {
            Operation::Update => Some(new_content(edit)?),
            _ => None,
        };
        let written_hash = new.map(|new| match by_heading {
            true => content_hash(&markdown::as_stored(new)),
            false => content_hash(new),
        });
        if let Some(outcome) = check_base(
            edit,
            key,
            &split(&file.text)[index].content,
            written_hash.as_ref(),
        ) {
            return Ok(outcome);
        }

        // The text of the file after the write. No text: the write removes the file.
        let new_text = match (new, by_heading) {
            (Some(new), true) => Some(markdown::replace_section(&file.text, index, new, split)?),
            (Some(new), false) => Some(markdown::replace_text(&file.text, new)),
            (None, true) => Some(markdown::remove_section(&file.text, index, split)?),
            (None, false) => None,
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
        if new.is_none() {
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

    /// Add a record to the source with `create_target`.
    fn create(&mut self, edit: &Edit) -> Result<Outcome> {
        let content = new_content(edit)?;
        let source = self.map.create_source()?;
        let src = &self.map.memory_sources[source];
        let path = src.create_path(&format!("curated-{}", edit.id))?;
        if source_of(&self.map, &path) != Some(source) || path.starts_with(".git/") {
            bail!(
                "the export does not read {path} with the create target `{}`: check the globs \
                 of the sources before it in {MAP_FILE}",
                src.id
            );
        }
        if is_alfignored(&self.ignored, &path) {
            bail!(".alfignore excludes {path}, so the export would not show a new record");
        }
        check_target(self.workspace, &path)?;

        match src.chunking {
            ChunkingMode::ByHeading => self.create_section(source, path, content),
            ChunkingMode::PerFile => self.create_file(source, path, content),
            ChunkingMode::SqliteRows => self
                .databases
                .iter_mut()
                .find(|database| database.path == path)
                .with_context(|| {
                    format!("the database {path} does not exist: alf does not make one")
                })?
                .create(edit.id, content),
        }
    }

    /// Add a section at the end of the file `path`.
    fn create_section(&mut self, source: usize, path: String, content: &str) -> Result<Outcome> {
        let split = |text: &str| split_file(ChunkingMode::ByHeading, text);
        let found = self.files.iter().position(|file| file.path == path);
        if let Some(refusal) = found.and_then(|f| self.files[f].refusal.as_ref()) {
            bail!("{refusal}");
        }
        let current = found.map(|f| self.files[f].text.as_str());

        let records = split(current.unwrap_or_default());
        let texts = records.iter().map(|r| r.content.as_str());
        if let Some(index) = markdown::find_section(texts, content, split) {
            return Ok(Outcome::AlreadyApplied {
                target_key: record_ids(self.agent_id, &path, &records)[index].to_string(),
                written_hash: Some(content_hash(&records[index].content)),
            });
        }
        let section = markdown::new_section(content, split);
        let text = markdown::add_section(current.unwrap_or_default(), &section, split)?;
        if let Some(outcome) = self.write_new(&path, current, &text)? {
            return Ok(outcome);
        }

        // `add_section` checked that the new section is the last record.
        let records = split(&text);
        let key = record_ids(self.agent_id, &path, &records)[records.len() - 1].to_string();
        let written_hash = content_hash(&records[records.len() - 1].content);
        let wrote = vec![self.workspace.join(&path)];
        match found {
            Some(f) => {
                self.files[f].text = text;
                self.files[f].keys.push(key.clone());
            }
            None => self.files.push(StoreFile {
                source: Some(source),
                path,
                text,
                chunking: ChunkingMode::ByHeading,
                refusal: None,
                keys: vec![key.clone()],
            }),
        }
        Ok(Outcome::Applied {
            target_key: key,
            written_hash: Some(written_hash),
            wrote,
        })
    }

    /// Add the file `path`.
    fn create_file(&mut self, source: usize, path: String, content: &str) -> Result<Outcome> {
        let written_hash = content_hash(content);
        if let Some(file) = self.files.iter().find(|file| {
            file.source == Some(source)
                && !file.keys.is_empty()
                && content_hash(&file.text) == written_hash
        }) {
            let records = split_file(file.chunking, &file.text);
            return Ok(Outcome::AlreadyApplied {
                target_key: record_ids(self.agent_id, &file.path, &records)[0].to_string(),
                written_hash: Some(written_hash),
            });
        }
        let absolute = self.workspace.join(&path);
        if absolute.exists() {
            bail!("{path} exists already, with another text");
        }
        if let Some(outcome) = self.write_new(&path, None, content)? {
            return Ok(outcome);
        }

        let records = split_file(ChunkingMode::PerFile, content);
        let key = record_ids(self.agent_id, &path, &records)[0].to_string();
        self.files.push(StoreFile {
            source: Some(source),
            path,
            text: content.to_string(),
            chunking: ChunkingMode::PerFile,
            refusal: None,
            keys: vec![key.clone()],
        });
        Ok(Outcome::Applied {
            target_key: key,
            written_hash: Some(written_hash),
            wrote: vec![absolute],
        })
    }

    /// Write a file for a new record. Returns the outcome when it writes nothing.
    fn write_new(&self, path: &str, current: Option<&str>, text: &str) -> Result<Option<Outcome>> {
        let absolute = self.workspace.join(path);
        if !absolute.parent().is_some_and(Path::is_dir) {
            bail!("the folder of {path} does not exist: alf does not make one");
        }
        if current.is_none() {
            // `Store::read` skips such a file.
            if let Ok(bytes) = std::fs::read(&absolute) {
                if std::str::from_utf8(&bytes).is_err() {
                    bail!("{path} is not valid UTF-8");
                }
            }
        }
        let written = replace_if_unchanged(self.workspace, path, current, text)?;
        Ok((!written).then(|| changed_by_agent(path)))
    }
}

const IDENTITY_KEY: &str = "identity_profile";

/// Why alf must not change the records of `src`.
pub(crate) fn refusal_of(src: &MemorySourceSpec) -> Option<String> {
    (parse_memory_type(&src.memory_type) == MemoryType::Episodic).then(|| {
        format!(
            "the source `{}` is episodic: alf does not change episodic records",
            src.id
        )
    })
}

/// Compare the edit with the text `current` of its target. Returns the outcome
/// when there is nothing to write. `new_hash` is the hash of the target after
/// the write, or `None` for a delete.
pub(crate) fn check_base(
    edit: &Edit,
    key: &str,
    current: &str,
    new_hash: Option<&String>,
) -> Option<Outcome> {
    let current_hash = content_hash(current);
    if new_hash == Some(&current_hash) {
        return Some(Outcome::AlreadyApplied {
            target_key: key.to_string(),
            written_hash: Some(current_hash),
        });
    }
    (edit.base_hash.as_ref() != Some(&current_hash))
        .then_some(Outcome::NeedsReview { current_hash })
}

pub(crate) fn new_content(edit: &Edit) -> Result<&str> {
    let content = edit.content.as_deref().unwrap_or_default();
    if content.trim().is_empty() {
        bail!("the edit has no text");
    }
    Ok(content)
}

pub(crate) fn changed_by_agent(path: &str) -> Outcome {
    Outcome::Deferred {
        reason: format!("{path} changed while alf applied the edits"),
    }
}
