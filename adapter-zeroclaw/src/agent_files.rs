//! The text files in the own folder of one agent.
//!
//! ZeroClaw keeps SOUL.md, USER.md, MEMORY.md and similar files of each agent
//! in `agents/<alias>/workspace` below the install folder, or in the folder
//! that `[agents.<alias>.workspace] path` names. In the older layout these
//! files are in the install folder, and the export of each agent holds them.

use std::path::{Component, Path, PathBuf};

use alf_core::curation::files::check_target;

use crate::config_parser::{agent_workspace_path, discovered_config_agents};
use crate::export::{is_alfignored, load_alfignore, ROOT_FILES};

/// The long-term memory that ZeroClaw adds to the prompt of the agent. The
/// older layout has no such file that alf reads.
pub(crate) const MEMORY_FILE: &str = "MEMORY.md";

/// The files of the own folder of one agent that alf backs up.
#[derive(Default)]
pub struct AgentFiles {
    /// The name of each file, and its path relative to the install folder.
    pub(crate) own: Vec<(&'static str, String)>,
    /// How many files `.alfignore` leaves out.
    pub(crate) ignored: u32,
    pub(crate) warnings: Vec<String>,
    /// Another agent that uses the same folder.
    pub(crate) shared_with: Option<String>,
}

impl AgentFiles {
    /// Find the files of the agent `alias`. With no alias there are none.
    pub(crate) fn find(install: &Path, raw_toml: &str, alias: Option<&str>) -> Self {
        let mut files = Self::default();
        let Some(alias) = alias else {
            return files;
        };
        let folder = match own_folder(install, raw_toml, alias) {
            Ok(folder) => folder,
            Err(reason) => {
                files.warnings.push(format!(
                    "the files of the agent `{alias}` are not in the backup: {reason}"
                ));
                return files;
            }
        };
        files.shared_with = others_in(install, raw_toml, alias, &install.join(&folder)).next();

        let (ignore, _) = load_alfignore(install);
        let mut refused = None;
        for name in names_in(&folder) {
            let path = join(&folder, name);
            if install.join(&path).symlink_metadata().is_err() {
                continue;
            }
            if is_alfignored(&ignore, &path) {
                files.ignored += 1;
            } else if let Err(e) = check_target(install, &path) {
                // The link can lead to a file of another agent.
                refused = Some(e);
            } else {
                files.own.push((name, path));
            }
        }
        if let Some(e) = refused {
            files.warnings.push(format!(
                "not all files of the agent `{alias}` are in the backup: {e:#}"
            ));
        }
        files
    }

    /// Where alf reads the file `name` of the agent, relative to the install
    /// folder: in the own folder of the agent, else in the install folder.
    pub(crate) fn path<'a>(&'a self, name: &'a str) -> &'a str {
        self.own_path(name).unwrap_or(name)
    }

    pub(crate) fn own_path(&self, name: &str) -> Option<&str> {
        let (_, path) = self.own.iter().find(|(own, _)| *own == name)?;
        Some(path)
    }
}

/// The paths that the files of the agent have in its own folder, relative to
/// the install folder. A file does not have to exist.
pub(crate) fn own_paths(install: &Path, raw_toml: &str, alias: &str) -> Vec<String> {
    let folder = own_folder(install, raw_toml, alias);
    folder.map_or(Vec::new(), |folder| {
        names_in(&folder).map(|name| join(&folder, name)).collect()
    })
}

/// The agent whose default folder holds `path`, relative to the install folder.
pub(crate) fn owner(path: &str) -> Option<&str> {
    let (alias, _) = path.strip_prefix("agents/")?.split_once('/')?;
    Some(alias)
}

/// The names that alf looks for in `folder`. The export of each agent has the
/// other files of the install folder already.
fn names_in(folder: &str) -> impl Iterator<Item = &'static str> {
    let root_files = if folder.is_empty() { &[] } else { ROOT_FILES };
    root_files.iter().copied().chain([MEMORY_FILE])
}

/// The folder of the agent, relative to the install folder. It is empty when
/// the agent works in the install folder. The error says why alf reads no
/// folder.
fn own_folder(install: &Path, raw_toml: &str, alias: &str) -> Result<String, String> {
    let default = format!("agents/{alias}/workspace");
    let Some(path) = agent_workspace_path(raw_toml, alias) else {
        return Ok(default);
    };
    let folder = relative_to(install, &path).ok_or(format!(
        "its workspace path {} in config.toml is outside the ZeroClaw folder",
        path.display()
    ))?;
    if folder == default {
        return Ok(default);
    }
    let other = owner(&format!("{folder}/"))
        .filter(|other| *other != alias)
        .map(str::to_string)
        .or_else(|| others_in(install, raw_toml, alias, &install.join(&folder)).next());
    match other {
        Some(other) => Err(format!(
            "its workspace path in config.toml is a folder of the agent `{other}`"
        )),
        None => Ok(folder),
    }
}

/// The other agents of `config.toml` that use `folder`.
fn others_in<'a>(
    install: &'a Path,
    raw_toml: &'a str,
    alias: &'a str,
    folder: &'a Path,
) -> impl Iterator<Item = String> + 'a {
    let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let folder = real(folder);
    discovered_config_agents(raw_toml)
        .into_iter()
        .filter(move |other| {
            let path = agent_workspace_path(raw_toml, other)
                .unwrap_or_else(|| install.join("agents").join(other).join("workspace"));
            other != alias && real(&path) == folder
        })
}

fn relative_to(install: &Path, path: &Path) -> Option<String> {
    let below = |base: &Path, path: &Path| {
        let parts = path.strip_prefix(base).ok()?.components();
        let parts: Option<Vec<_>> = parts
            .map(|part| match part {
                Component::Normal(name) => name.to_str().map(str::to_string),
                _ => None,
            })
            .collect();
        Some(parts?.join("/"))
    };
    let real = |path: &Path| -> Option<PathBuf> { path.canonicalize().ok() };
    below(install, path).or_else(|| below(&real(install)?, &real(path)?))
}

fn join(folder: &str, name: &str) -> String {
    match folder {
        "" => name.to_string(),
        _ => format!("{folder}/{name}"),
    }
}
