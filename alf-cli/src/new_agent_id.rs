//! Give an agent that never synced a new ID.
//!
//! The ID of a new agent comes from its workspace path. When the service holds
//! that ID for another account, `alf sync` takes a random one. Everything on
//! this host that carries the ID changes with it: the vault, the vault key, the
//! mapping row and `.alf-agent-id`.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use uuid::Uuid;

use crate::commands::mcp::server_default_key_path;
use crate::config::Config;
use crate::selector::SelectedAgent;
use crate::vault_key;

/// The caller holds the agent locks of both IDs. The order keeps the vault
/// readable if the process stops at any step: copy, switch, then remove.
pub(crate) fn assign(
    config: &mut Config,
    selected: &mut SelectedAgent,
    workspace: &Path,
    new_id: Uuid,
) -> Result<()> {
    let old_id = selected.alf_agent_id;
    let old_files = secret_files(&selected.runtime, old_id)?;
    let new_files = secret_files(&selected.runtime, new_id)?;
    for (from, to) in old_files.iter().zip(&new_files) {
        if from.is_file() {
            if let Some(dir) = to.parent() {
                fs::create_dir_all(dir)
                    .with_context(|| format!("Failed to create {}", dir.display()))?;
            }
            // `fs::copy` keeps the permissions of the file (0600).
            fs::copy(from, to).with_context(|| {
                format!("Failed to copy {} to {}", from.display(), to.display())
            })?;
        }
    }

    config.update_locked(|config| {
        let row = config
            .agents
            .iter_mut()
            .find(|row| row.alf_agent_id == old_id)
            .with_context(|| format!("No [[agents]] row has the ID {old_id}"))?;
        row.alf_agent_id = new_id;
        Ok(())
    })?;

    for dir in [workspace, selected.workspace.as_path()] {
        let id_file = dir.join(alf_core::AGENT_ID_FILE);
        if id_file.is_file() {
            fs::write(&id_file, new_id.to_string())
                .with_context(|| format!("Failed to write {}", id_file.display()))?;
        }
    }

    for from in &old_files {
        let _ = fs::remove_file(from);
    }
    selected.alf_agent_id = new_id;
    Ok(())
}

/// The vault file and the vault key file of an agent.
fn secret_files(runtime: &str, agent_id: Uuid) -> Result<[PathBuf; 2]> {
    Ok([
        vault_key::default_vault_path(Some(agent_id))?,
        server_default_key_path(runtime, Some(agent_id))?,
    ])
}
