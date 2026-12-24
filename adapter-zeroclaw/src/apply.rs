//! Apply approved edits to a live ZeroClaw install (specification Section 6.5).
//!
//! | Target | Write |
//! |---|---|
//! | Row of `brain.db` | Update or delete the row, see [`crate::row_edits`] |
//! | Section of `memory/**/*.md`, when the export reads no `brain.db` | Replace or remove the section |
//! | Section of the `MEMORY.md` in the own folder of the agent | Replace or remove the section |
//! | New memory record | New row of `brain.db` with the category `core`, or new section of this `MEMORY.md` when the agent has the Markdown backend |
//! | Episodic row, daily file, session file | None: the edit fails |
//! | Identity blocks and the user profile | Replace the file |
//! | Identity in the AIEOS format | None: the edit fails |

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use uuid::Uuid;

use alf_core::curation::files::{check_target, replace_if_unchanged};
use alf_core::curation::markdown;
use alf_core::{content_hash, AgentBinding, Edit, EditResult, Layer, Operation, Outcome};

use crate::agent_files::{AgentFiles, MEMORY_FILE};
use crate::config_parser::{agent_setting, IdentityFormat, MemoryBackend, ZeroClawConfig};
use crate::export::{discover_agents, load_config, resolve_brain_db, zeroclaw_home};
use crate::identity_parser::{load_aieos_json, read_optional};
use crate::markdown_parser::{is_episodic, memory_files, record_ids, split_markdown_sections};
use crate::row_edits::AgentRows;

/// Apply `edits` in order. Returns one result for each edit.
pub(crate) fn apply_edits(
    binding: &AgentBinding,
    alf_agent_id: Uuid,
    edits: &[Edit],
) -> Vec<EditResult> {
    let mut store = match Store::read(binding, alf_agent_id) {
        Ok(store) => store,
        Err(e) => {
            let reason = format!("alf cannot read the ZeroClaw install: {e:#}");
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

/// One text file of the install that holds targets.
struct StoreFile {
    layer: Layer,
    /// Relative to the install folder.
    path: String,
    text: String,
    /// The target key of each record, in file order. A write can change the ID
    /// of this record and of equal sections, but an edit names the ID from
    /// before the first write. So the keys keep their values.
    keys: Vec<String>,
    /// Only the backup of this agent holds the file.
    own: bool,
}

/// Where the export reads the memory of the agent.
enum Memory {
    Rows(AgentRows),
    /// The Markdown files. The text says why no new record can go there.
    Files(&'static str),
    /// Nowhere, or not where the agent keeps it. The text says why.
    Unsupported(String),
}

/// The stores of the agent as the export reads them.
struct Store {
    install: PathBuf,
    alias: String,
    memory: Memory,
    /// The identity of the agent is an AIEOS document.
    aieos: bool,
    files: Vec<StoreFile>,
    /// The agent keeps its memory in the `MEMORY.md` of its own folder.
    create_in_file: bool,
    /// Another agent that uses the folder of this one.
    shared_with: Option<String>,
    alf_agent_id: Uuid,
}

impl Store {
    fn read(binding: &AgentBinding, alf_agent_id: Uuid) -> Result<Self> {
        let install = zeroclaw_home(&binding.workspace);
        if !install.is_dir() {
            bail!("the directory {} does not exist", install.display());
        }
        let config = load_config(&install)?;
        let alias = binding.runtime_agent.clone();
        let memory = memory_store(&install, &config, binding, alf_agent_id)?;
        let agent_files = AgentFiles::find(&install, &config.raw_toml, Some(&alias));

        let mut files = Vec::new();
        if matches!(memory, Memory::Files(_)) {
            for (path, file) in memory_files(&install) {
                let text = fs::read_to_string(&file)
                    .with_context(|| format!("Failed to read {}", file.display()))?;
                let ids = record_ids(alf_agent_id, &path, &split_markdown_sections(&text));
                files.push(StoreFile {
                    layer: Layer::Memory,
                    path,
                    text,
                    keys: ids.iter().map(Uuid::to_string).collect(),
                    own: false,
                });
            }
        }
        // The export reads no records from a file that is not text.
        let own_memory = agent_files.own_path(MEMORY_FILE).and_then(|path| {
            let text = fs::read_to_string(install.join(path)).ok()?;
            Some((path.to_string(), text))
        });
        let backend = agent_setting(&config.raw_toml, &alias, "memory", "backend");
        let create_in_file = own_memory.is_some()
            && backend.map_or(config.memory_backend == MemoryBackend::Markdown, |own| {
                own == "markdown"
            });
        if let Some((path, text)) = own_memory {
            let ids = record_ids(alf_agent_id, MEMORY_FILE, &split_markdown_sections(&text));
            files.push(StoreFile {
                layer: Layer::Memory,
                path,
                text,
                keys: ids.iter().map(Uuid::to_string).collect(),
                own: true,
            });
        }
        let principal = alf_core::ids::principal_id(alf_agent_id, "human").to_string();
        for (layer, key, name) in [
            (Layer::Identity, "soul", "SOUL.md"),
            (Layer::Identity, "identity_profile", "IDENTITY.md"),
            (Layer::Identity, "operating_instructions", "AGENTS.md"),
            (Layer::Principal, principal.as_str(), "USER.md"),
        ] {
            let path = agent_files.path(name);
            if let Some(text) = read_optional(&install, path) {
                files.push(StoreFile {
                    layer,
                    path: path.to_string(),
                    text,
                    keys: vec![key.to_string()],
                    own: agent_files.own_path(name).is_some(),
                });
            }
        }

        // ZeroClaw 0.8.2 and later have the identity format for each agent.
        let aieos = agent_setting(&config.raw_toml, &alias, "identity", "format").as_deref()
            == Some("aieos")
            || (config.identity_format == IdentityFormat::Aieos
                && load_aieos_json(&install, &config)?.is_some());
        Ok(Self {
            install,
            alias,
            memory,
            aieos,
            files,
            create_in_file,
            shared_with: agent_files.shared_with,
            alf_agent_id,
        })
    }

    fn apply(&mut self, edit: &Edit) -> Result<Outcome> {
        if edit.layer != Layer::Memory && edit.operation != Operation::Update {
            bail!("the layers identity and principal accept only an update");
        }
        if edit.layer == Layer::Identity && self.aieos {
            bail!("AIEOS identity: edit it in the AIEOS file");
        }
        if edit.operation == Operation::Create {
            if self.create_in_file {
                return self.create_section(edit);
            }
            if let Memory::Unsupported(reason) = &self.memory {
                bail!("{reason}");
            }
            let content = new_content(edit)?;
            return match &mut self.memory {
                Memory::Rows(rows) => rows.create(edit, content),
                Memory::Files(reason) => bail!("{reason}"),
                Memory::Unsupported(reason) => bail!("{reason}"),
            };
        }

        let key = edit
            .target_key
            .as_deref()
            .context("the edit names no target")?;
        let found = self.files.iter().enumerate().find_map(|(f, file)| {
            let index = file.keys.iter().position(|k| k == key)?;
            (file.layer == edit.layer).then_some((f, index))
        });
        if let Some((f, index)) = found {
            return self.change_text(edit, key, f, index);
        }
        match (edit.layer, &mut self.memory) {
            (Layer::Memory, Memory::Rows(rows)) => {
                if let Some(outcome) = rows.change(edit, key)? {
                    return Ok(outcome);
                }
            }
            (Layer::Memory, Memory::Unsupported(reason)) => bail!("{reason}"),
            _ => {}
        }
        if edit.operation == Operation::Delete {
            return Ok(Outcome::AlreadyApplied {
                target_key: key.to_string(),
                written_hash: None,
            });
        }
        bail!("the ZeroClaw install does not hold the target of the edit ({key})");
    }

    /// Replace or remove section `index` of file `f`, or replace the file.
    fn change_text(&mut self, edit: &Edit, key: &str, f: usize, index: usize) -> Result<Outcome> {
        let file = &self.files[f];
        let by_heading = file.layer == Layer::Memory;
        if by_heading && is_episodic(&file.path) {
            bail!(
                "{} is a daily file or a session file: alf does not change episodic records",
                file.path
            );
        }
        self.check_owner(file)?;
        check_target(&self.install, &file.path)?;

        let new = match edit.operation {
            Operation::Update => Some(new_content(edit)?),
            _ => None,
        };
        let written_hash = new.map(|new| match by_heading {
            true => content_hash(&markdown::as_stored(new)),
            false => content_hash(new),
        });
        let current = match by_heading {
            true => split_markdown_sections(&file.text)[index].content.clone(),
            false => file.text.clone(),
        };
        if let Some(outcome) = check_base(edit, key, &current, written_hash.as_ref()) {
            return Ok(outcome);
        }

        // Only a memory record has a delete, and it is always a section.
        let text = match new {
            Some(new) if by_heading => {
                markdown::replace_section(&file.text, index, new, split_markdown_sections)?
            }
            Some(new) => markdown::replace_text(&file.text, new),
            None => markdown::remove_section(&file.text, index, split_markdown_sections)?,
        };
        if !replace_if_unchanged(&self.install, &file.path, Some(&file.text), &text)? {
            return Ok(Outcome::Deferred {
                reason: format!("{} changed while alf applied the edits", file.path),
            });
        }
        let wrote = vec![self.install.join(&file.path)];

        let file = &mut self.files[f];
        if new.is_none() {
            file.keys.remove(index);
        }
        file.text = text;
        Ok(Outcome::Applied {
            target_key: key.to_string(),
            written_hash,
            wrote,
        })
    }

    /// Fails when another agent also uses the file.
    fn check_owner(&self, file: &StoreFile) -> Result<()> {
        let other = if file.own {
            self.shared_with.clone()
        } else {
            // The export of each agent holds the files of the install folder.
            let mut agents = discover_agents(&self.install)?.into_iter();
            agents
                .find(|agent| agent.default_enabled && agent.runtime_agent != self.alias)
                .map(|agent| agent.runtime_agent)
        };
        if let Some(other) = other {
            bail!(
                "{} belongs also to the agent `{other}` of this ZeroClaw install, so an edit of \
                 one agent must not change it",
                file.path
            );
        }
        Ok(())
    }

    /// Add a section at the end of the `MEMORY.md` in the folder of the agent.
    fn create_section(&mut self, edit: &Edit) -> Result<Outcome> {
        let content = new_content(edit)?;
        let own_memory = |file: &StoreFile| file.own && file.layer == Layer::Memory;
        let f = self.files.iter().position(own_memory);
        let f = f.context("the agent has no MEMORY.md")?;
        let file = &self.files[f];
        self.check_owner(file)?;
        check_target(&self.install, &file.path)?;

        let key_of = |sections: &[_], index: usize| {
            record_ids(self.alf_agent_id, MEMORY_FILE, sections)[index].to_string()
        };
        let sections = split_markdown_sections(&file.text);
        let texts = sections.iter().map(|s| s.content.as_str());
        if let Some(index) = markdown::find_section(texts, content, split_markdown_sections) {
            return Ok(Outcome::AlreadyApplied {
                target_key: key_of(&sections, index),
                written_hash: Some(content_hash(&sections[index].content)),
            });
        }

        let section = markdown::new_section(content, split_markdown_sections);
        let text = markdown::add_section(&file.text, &section, split_markdown_sections)?;
        if !replace_if_unchanged(&self.install, &file.path, Some(&file.text), &text)? {
            return Ok(Outcome::Deferred {
                reason: format!("{} changed while alf applied the edits", file.path),
            });
        }
        // `add_section` checked that the new section is the last record.
        let sections = split_markdown_sections(&text);
        let index = sections.len() - 1;
        let key = key_of(&sections, index);
        let written_hash = content_hash(&sections[index].content);
        let wrote = vec![self.install.join(&file.path)];

        let file = &mut self.files[f];
        file.keys.push(key.clone());
        file.text = text;
        Ok(Outcome::Applied {
            target_key: key,
            written_hash: Some(written_hash),
            wrote,
        })
    }
}

/// The memory store of the agent, with the rules of the export.
fn memory_store(
    install: &Path,
    config: &ZeroClawConfig,
    binding: &AgentBinding,
    alf_agent_id: Uuid,
) -> Result<Memory> {
    let alias = &binding.runtime_agent;
    let database = match config.memory_backend {
        MemoryBackend::Sqlite => resolve_brain_db(install),
        MemoryBackend::Markdown => None,
        MemoryBackend::None | MemoryBackend::Unsupported => {
            return Ok(Memory::Unsupported(
                "alf does not read the memory backend of this ZeroClaw install (config.toml, \
                 [memory] backend), so it cannot change the memory"
                    .to_string(),
            ));
        }
    };
    // An agent can have its own backend. The export does not read this setting.
    let own = agent_setting(&config.raw_toml, alias, "memory", "backend").unwrap_or_default();
    if own == "none" || (own == "markdown" && database.is_some()) {
        return Ok(Memory::Unsupported(format!(
            "the agent `{alias}` has its own memory backend `{own}` in config.toml, and alf does \
             not read it, so the agent would not see the edit"
        )));
    }
    let Some(database) = database else {
        return Ok(Memory::Files(match config.memory_backend {
            MemoryBackend::Sqlite => {
                "this ZeroClaw install has no brain.db yet: ZeroClaw makes it when an agent first \
                 uses its memory"
            }
            _ => {
                "alf does not add a record to the Markdown memory of ZeroClaw: the agent keeps it \
                 in the MEMORY.md of its folder, and the backup has no such file"
            }
        }));
    };
    let path = database.strip_prefix(install)?;
    Ok(Memory::Rows(AgentRows {
        install: install.to_path_buf(),
        path: path.to_string_lossy().replace('\\', "/"),
        alf_agent_id,
        alias: alias.clone(),
        runtime_id: binding.runtime_agent_id.clone(),
        busy: None,
    }))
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
