//! Approved edits on the agent host: get them from the service, write them into
//! the live store, check the export, and report the results.
//!
//! `alf sync` runs these steps under the per-agent lock:
//!
//! 1. Send the results that an earlier sync could not send ([`Edits::report`]).
//! 2. Get the approved edits and write them ([`Edits::fetch_and_apply`]). A head
//!    restore runs this step too ([`apply_after_restore`]).
//! 3. Export, and match the records with the base ([`Edits::match_records`]).
//! 4. Compare the export with each written edit ([`Edits::check`]).
//! 5. After the push, store which sync carried the edits ([`Edits::settle`]).
//! 6. Send the results ([`Edits::report`]).
//!
//! No step fails a sync. An edit without a result stays approved, and the next
//! sync gets it again.
//!
//! `~/.alf/state/{agent}.edits.json` holds each outcome from the write until the
//! service takes the result. After a crash, the next sync continues from there.
//! When the crash came before the file, the adapter finds the new text in the
//! store and writes nothing. The file holds no text of an edit.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use alf_core::curation::markdown::as_stored;
use alf_core::reconcile::{reconcile, reconcile_with_hints, ReconcileOutcome, UpdateHint};
use alf_core::{
    content_hash, Adapter, AgentBinding, AlfReader, Edit, Identity, Layer, MemoryRecord, Operation,
    Outcome, PrincipalsDocument,
};

use crate::api_client::{ApiClient, EditReport, SyncRef};
use crate::commands::mcp::watch::{lock::try_acquire, lock_path};
use crate::config::Config;
use crate::fs_private::write_private_atomic;
use crate::output::Progress;
use crate::schema::{EditItem, EditStatus, EditsStatus, EditsSummary};
use crate::state::{local_base_path, AgentState};

const NOT_SHOWN: &str = "the export does not show the edit";

// ---------------------------------------------------------------------------
// State file
// ---------------------------------------------------------------------------

/// The content of `~/.alf/state/{agent}.edits.json`.
#[derive(Debug, Default, Serialize, Deserialize)]
struct EditsState {
    /// When the service last answered a request for approved edits.
    #[serde(default)]
    last_checked_at: Option<DateTime<Utc>>,
    #[serde(default)]
    results: Vec<StoredResult>,
    /// For a delete of a record with an equal copy: the number of copies before
    /// the write. After a crash between the write and its result, only this number
    /// tells whether the record is gone: the other copy can take over its ID.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    started_deletes: BTreeMap<Uuid, usize>,
}

/// The outcome of one edit.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredResult {
    edit_id: Uuid,
    layer: Layer,
    operation: Operation,
    status: EditStatus,
    /// The key that the service uses. For a new record that is not settled yet,
    /// the ID that the record had right after the write.
    target_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    written_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    current_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    /// Nothing changes the result any more: the service can have it. An applied
    /// edit waits here for the check of the export and for the push.
    settled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sync: Option<SyncRef>,
    #[serde(skip)]
    check: Option<Check>,
}

/// Where the check found a written edit.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Check {
    /// An earlier sync carried it.
    Base,
    /// The sync of this export carries it.
    Export,
    Nowhere,
}

impl StoredResult {
    /// The edit is written, and no sync is known to carry it yet.
    fn is_open(&self) -> bool {
        !self.settled
    }

    /// The target of an edit of the layer memory.
    fn record_id(&self) -> Option<Uuid> {
        (self.layer == Layer::Memory)
            .then(|| Uuid::parse_str(self.target_key.as_deref()?).ok())
            .flatten()
    }
}

fn state_path(agent_id: Uuid) -> Result<PathBuf> {
    Ok(AgentState::state_dir()?.join(format!("{agent_id}.edits.json")))
}

fn load_state(path: &Path) -> Result<EditsState> {
    match fs::read_to_string(path) {
        Ok(text) => {
            serde_json::from_str(&text).with_context(|| format!("cannot parse {}", path.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(EditsState::default()),
        Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
    }
}

fn save_state(path: &Path, state: &EditsState) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    write_private_atomic(path, &serde_json::to_string_pretty(state)?)
        .with_context(|| format!("cannot write {}", path.display()))
}

/// The edits part of `alf help status` and `alf_status`.
pub(crate) fn status(agent_id: Uuid) -> EditsStatus {
    let state = state_path(agent_id).and_then(|path| load_state(&path));
    let state = state.unwrap_or_default();
    EditsStatus {
        unreported_results: state.results.len(),
        last_checked_at: state.last_checked_at,
    }
}

/// Remove the state file (`alf purge`).
pub(crate) fn delete_state(agent_id: Uuid) -> Result<()> {
    let path = state_path(agent_id)?;
    match fs::remove_file(&path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("cannot delete {}", path.display()))
        }
        _ => Ok(()),
    }
}

/// Before a head restore replaces the store: forget each outcome that no sync
/// carried. The restore can undo the write, and the edit is still approved, so
/// the host gets it again and compares it with the restored store.
pub(crate) fn forget_outcomes_before_restore(agent_id: Uuid) -> Result<()> {
    let path = state_path(agent_id)?;
    // A file that cannot be parsed holds nothing that the next step uses.
    let mut state = load_state(&path).unwrap_or_default();
    let before = state.results.len();
    state
        .results
        .retain(|r| r.settled && r.status == EditStatus::Applied);
    if state.results.len() == before && state.started_deletes.is_empty() {
        return Ok(());
    }
    state.started_deletes.clear();
    save_state(&path, &state)
}

// ---------------------------------------------------------------------------
// Layers of an archive
// ---------------------------------------------------------------------------

/// The layers of an archive that an edit can change.
#[derive(Clone, Copy)]
pub(crate) struct Layers<'a> {
    pub memory: &'a [MemoryRecord],
    pub identity: Option<&'a Identity>,
    pub principals: Option<&'a PrincipalsDocument>,
}

impl<'a> Layers<'a> {
    /// The text of a target.
    fn text(&self, layer: Layer, key: &str) -> Option<&'a str> {
        match layer {
            Layer::Memory => {
                let id = Uuid::parse_str(key).ok()?;
                let record = self.memory.iter().find(|r| r.id == id)?;
                Some(&record.content)
            }
            Layer::Identity => {
                let prose = self.identity?.prose.as_ref()?;
                match key {
                    "soul" => prose.soul.as_deref(),
                    "operating_instructions" => prose.operating_instructions.as_deref(),
                    "identity_profile" => prose.identity_profile.as_deref(),
                    _ => None,
                }
            }
            Layer::Principal => {
                let id = Uuid::parse_str(key).ok()?;
                let principal = self.principals?.principals.iter().find(|p| p.id == id)?;
                principal.profile.prose.as_ref()?.user_profile.as_deref()
            }
        }
    }

    fn shows(&self, result: &StoredResult) -> bool {
        let Some(key) = &result.target_key else {
            return false;
        };
        let text = self.text(result.layer, key);
        match result.operation {
            Operation::Delete => text.is_none(),
            _ => text.is_some() && text.map(content_hash) == result.written_hash,
        }
    }
}

/// How many records have each text, by its content hash.
fn count_texts<'a>(records: impl Iterator<Item = &'a MemoryRecord>) -> HashMap<String, usize> {
    let mut counts = HashMap::new();
    for record in records {
        *counts.entry(content_hash(&record.content)).or_default() += 1;
    }
    counts
}

/// The key of a row in the `brain.db` of ZeroClaw. It is unique for each agent.
/// When an agent deletes a memory and saves it again, the new row has another ID
/// and the same key.
fn zeroclaw_key(record: &MemoryRecord) -> Option<&str> {
    let is_row =
        record.source.runtime == "zeroclaw" && record.source.origin.as_deref() == Some("sqlite");
    let raw = record.raw_source_format.as_ref().filter(|_| is_row)?;
    raw["key"].as_str()
}

fn copies(counts: &HashMap<String, usize>, hash: &str) -> usize {
    counts.get(hash).copied().unwrap_or(0)
}

/// Export the live store and read its memory records.
fn live_records(
    adapt: &dyn Adapter,
    binding: &AgentBinding,
    agent_id: Uuid,
) -> Result<Vec<MemoryRecord>> {
    let dir = tempfile::tempdir().context("Failed to create temp directory")?;
    let archive = dir.path().join("live.alf");
    adapt.export_agent(binding, agent_id, &archive)?;
    Ok(AlfReader::new(Cursor::new(fs::read(&archive)?))?.read_all_memory()?)
}

// ---------------------------------------------------------------------------
// The steps
// ---------------------------------------------------------------------------

/// The approved edits of one agent during one sync or restore. The caller holds
/// the lock of the agent.
pub(crate) struct Edits {
    agent_id: Uuid,
    path: PathBuf,
    state: EditsState,
    /// The service answered the request for edits.
    asked: bool,
    /// The IDs of the edits in that answer.
    fetched: HashSet<Uuid>,
    summary: EditsSummary,
    wrote: BTreeMap<PathBuf, Option<SystemTime>>,
}

impl Edits {
    pub fn open(agent_id: Uuid, progress: Progress) -> Result<Self> {
        let path = state_path(agent_id)?;
        let state = load_state(&path).unwrap_or_else(|e| {
            // The service still has each edit as approved, and the store shows
            // which of them are written.
            progress.emit(&format!("  ! Starting without the edit results: {e:#}"));
            EditsState::default()
        });
        Ok(Self {
            agent_id,
            path,
            state,
            asked: false,
            fetched: HashSet::new(),
            summary: EditsSummary::default(),
            wrote: BTreeMap::new(),
        })
    }

    /// Get the approved edits and write them into the live store. The sync goes on
    /// after an error, because the edits stay approved.
    pub fn fetch_and_apply(
        &mut self,
        client: &ApiClient,
        adapt: &dyn Adapter,
        binding: &AgentBinding,
        progress: Progress,
    ) {
        let edits = self.fetch(client, progress);
        self.apply_all(adapt, binding, edits, progress);
    }

    fn apply_all(
        &mut self,
        adapt: &dyn Adapter,
        binding: &AgentBinding,
        mut edits: Vec<Edit>,
        progress: Progress,
    ) {
        edits.retain(|e| self.result_of(e.id).is_none());
        if edits.is_empty() {
            return;
        }
        progress.emit(&format!("  Applying {} approved edit(s)...", edits.len()));
        let ids: Vec<Uuid> = edits.iter().map(|e| e.id).collect();
        if let Err(e) = self.apply(adapt, binding, edits, progress) {
            progress.emit(&format!("  ! Could not apply all approved edits: {e:#}"));
            for id in ids {
                let done = self.summary.items.iter().any(|item| item.edit_id == id);
                if !done && self.result_of(id).is_none() {
                    self.defer(id, "alf could not apply it now".to_string(), progress);
                }
            }
        }
        // The time before the export: a later change of the agent has another one.
        for (path, modified) in &mut self.wrote {
            *modified = fs::metadata(path).and_then(|m| m.modified()).ok();
        }
    }

    fn fetch(&mut self, client: &ApiClient, progress: Progress) -> Vec<Edit> {
        let pending = match client.pending_edits(self.agent_id) {
            Ok(Some(pending)) => pending,
            Ok(None) => return Vec::new(),
            Err(e) => {
                progress.emit(&format!(
                    "  ! Could not get the approved edits: {e:#}. The next sync asks again."
                ));
                return Vec::new();
            }
        };
        self.asked = true;
        self.summary.fetched = pending.edits.len();
        self.summary.more = pending.more;
        self.state.last_checked_at = Some(Utc::now());
        // Write nothing into the store when the outcomes have no place to go.
        let saved = self.save();

        let mut edits = Vec::new();
        for value in &pending.edits {
            let id = value["id"].as_str().and_then(|id| Uuid::parse_str(id).ok());
            self.fetched.extend(id);
            match (Edit::deserialize(value), &saved) {
                (Ok(edit), Ok(())) => edits.push(edit),
                (Ok(edit), Err(e)) => self.defer(edit.id, format!("{e:#}"), progress),
                // The error of the parser can hold a part of the text.
                (Err(_), _) => self.defer(
                    id.unwrap_or_default(),
                    "this version of alf does not know this kind of edit".to_string(),
                    progress,
                ),
            }
        }
        fault("after_fetch");
        edits
    }

    fn apply(
        &mut self,
        adapt: &dyn Adapter,
        binding: &AgentBinding,
        edits: Vec<Edit>,
        progress: Progress,
    ) -> Result<()> {
        let path = local_base_path(self.agent_id)?;
        let mut base = AlfReader::new(Cursor::new(fs::read(&path)?))
            .with_context(|| format!("cannot read {}", path.display()))?;
        let base_records = base.read_all_memory()?;
        let live = live_records(adapt, binding, self.agent_id)?;

        // The deletes that an earlier run wrote before it stopped.
        let counts = count_texts(live.iter());
        let live_copies = |edit: &Edit| copies(&counts, edit.base_hash.as_deref().unwrap_or(""));
        let started = std::mem::take(&mut self.state.started_deletes);
        let (gone, edits): (Vec<_>, Vec<_>) = edits.into_iter().partition(|edit| {
            started
                .get(&edit.id)
                .is_some_and(|before| live_copies(edit) < *before)
        });
        for edit in &gone {
            let outcome = Outcome::AlreadyApplied {
                target_key: String::new(),
                written_hash: None,
            };
            self.store(edit, outcome, progress);
        }
        let mut earlier: HashMap<&str, usize> = HashMap::new();
        for edit in &edits {
            let (Layer::Memory, Operation::Delete, Some(hash)) =
                (edit.layer, edit.operation, edit.base_hash.as_deref())
            else {
                continue;
            };
            let earlier = earlier.entry(hash).or_default();
            let before = live_copies(edit).saturating_sub(*earlier);
            *earlier += 1;
            if before > 1 {
                self.state.started_deletes.insert(edit.id, before);
            }
        }
        if !gone.is_empty() || !self.state.started_deletes.is_empty() {
            self.save()?;
        }

        // An edit names a record by its ID in the base. A read of the store can
        // give the record another ID, because that ID comes from its text.
        let (matched_base, hints) = self.matching(&base_records, &live, &edits);
        let matched = reconcile_with_hints(&matched_base, live.clone(), &hints);
        let mut live_ids: HashMap<Uuid, Uuid> = matched
            .records
            .iter()
            .zip(&live)
            .map(|(matched, live)| (matched.id, live.id))
            .collect();
        // The new row of a replaced ZeroClaw memory is another record for the sync.
        // An edit of the old row must still see the new text.
        for old in &base_records {
            let Some(key) = zeroclaw_key(old) else {
                continue;
            };
            if let Some(new) = live.iter().find(|r| zeroclaw_key(r) == Some(key)) {
                live_ids.entry(old.id).or_insert(new.id);
            }
        }

        let (notes, others): (Vec<_>, Vec<_>) =
            edits.into_iter().partition(|e| e.note_for.is_some());
        self.write(adapt, binding, &others, &live_ids, progress)?;
        let mut ready = Vec::new();
        for note in notes {
            let edit = note.note_for.unwrap_or_default();
            match self.result_of(edit).map(|r| r.status) {
                Some(EditStatus::Applied) => ready.push(note),
                // The service cancels the note when it gets the result of the edit.
                Some(_) => {}
                None if self.fetched.contains(&edit) => {
                    self.defer(note.id, "its edit is not applied yet".to_string(), progress)
                }
                // The service already has the edit as applied.
                None => ready.push(note),
            }
        }
        self.write(adapt, binding, &ready, &live_ids, progress)
    }

    /// Write `edits` into the live store, and their outcomes into the state file.
    fn write(
        &mut self,
        adapt: &dyn Adapter,
        binding: &AgentBinding,
        edits: &[Edit],
        live_ids: &HashMap<Uuid, Uuid>,
        progress: Progress,
    ) -> Result<()> {
        if edits.is_empty() {
            return Ok(());
        }
        let live_edits: Vec<Edit> = edits
            .iter()
            .map(|edit| {
                let mut edit = edit.clone();
                if edit.layer == Layer::Memory {
                    let key = edit.target_key.as_deref();
                    let id = key.and_then(|key| Uuid::parse_str(key).ok());
                    if let Some(live) = id.and_then(|id| live_ids.get(&id)) {
                        edit.target_key = Some(live.to_string());
                    }
                }
                edit
            })
            .collect();
        let results = adapt.apply_edits(binding, self.agent_id, &live_edits)?;
        fault("after_write");
        for edit in edits {
            match results.iter().find(|r| r.edit_id == edit.id) {
                Some(result) => self.store(edit, result.outcome.clone(), progress),
                None => self.defer(edit.id, "the adapter gave no result".to_string(), progress),
            }
        }
        self.state.started_deletes.clear();
        self.save()
    }

    fn store(&mut self, edit: &Edit, outcome: Outcome, progress: Progress) {
        let mut result = StoredResult {
            edit_id: edit.id,
            layer: edit.layer,
            operation: edit.operation,
            status: EditStatus::Applied,
            target_key: edit.target_key.clone(),
            written_hash: None,
            current_hash: None,
            reason: None,
            settled: false,
            sync: None,
            check: None,
        };
        match outcome {
            Outcome::Applied {
                target_key,
                written_hash,
                wrote,
            } => {
                result.target_key.get_or_insert(target_key);
                result.written_hash = written_hash;
                self.wrote
                    .extend(wrote.into_iter().map(|path| (path, None)));
            }
            Outcome::AlreadyApplied {
                target_key,
                written_hash,
            } => {
                result.target_key.get_or_insert(target_key);
                result.written_hash = written_hash;
            }
            Outcome::NeedsReview { current_hash } => {
                result.status = EditStatus::NeedsReview;
                result.current_hash = Some(current_hash);
                result.reason = Some("the target changed after the edit was made".to_string());
            }
            Outcome::Failed { reason } => {
                result.status = EditStatus::Failed;
                result.reason = Some(reason);
            }
            Outcome::Deferred { reason } => return self.defer(edit.id, reason, progress),
        }
        if result.status != EditStatus::Applied {
            result.settled = true;
            self.add_item(item_of(&result), progress);
        }
        self.state.results.push(result);
    }

    /// Leave an edit for the next sync.
    fn defer(&mut self, edit_id: Uuid, reason: String, progress: Progress) {
        let item = EditItem {
            edit_id,
            status: EditStatus::Deferred,
            target_key: None,
            reason: Some(reason),
        };
        self.add_item(item, progress);
    }

    /// What a reconcile must know about the edits: the base without the deleted
    /// records, and a hint for each updated record.
    ///
    /// A deleted record would pair with a new record under the same heading.
    ///
    /// `waiting` are the edits that have no outcome yet. Normally the store holds
    /// their old text. After a crash between the write and the state file, it
    /// holds the new one.
    fn matching(
        &self,
        base: &[MemoryRecord],
        live: &[MemoryRecord],
        waiting: &[Edit],
    ) -> (Vec<MemoryRecord>, Vec<UpdateHint>) {
        let mut updates: BTreeMap<Uuid, &str> = BTreeMap::new();
        let mut deleted: HashSet<Uuid> = HashSet::new();
        for result in self.state.results.iter().filter(|r| r.is_open()) {
            match (result.operation, result.record_id(), &result.written_hash) {
                (Operation::Update, Some(id), Some(hash)) => {
                    updates.insert(id, hash);
                }
                (Operation::Delete, Some(id), _) => {
                    deleted.insert(id);
                }
                _ => {}
            }
        }
        let base: Vec<MemoryRecord> = base
            .iter()
            .filter(|r| !deleted.contains(&r.id))
            .cloned()
            .collect();

        // Another record can hold the new text already. So a hint needs one more
        // copy of the text in the store than the other records of the base have.
        let in_base = count_texts(base.iter().filter(|r| !updates.contains_key(&r.id)));
        let in_store = count_texts(live.iter());
        let has_new_copy = |hash: &str| copies(&in_store, hash) > copies(&in_base, hash);
        let mut hints: Vec<UpdateHint> = updates
            .into_iter()
            .filter(|(_, hash)| has_new_copy(hash))
            .map(|(id, hash)| UpdateHint {
                id,
                written_hash: hash.to_string(),
            })
            .collect();
        for edit in waiting {
            let (Layer::Memory, Operation::Update, Some(key), Some(old), Some(content)) = (
                edit.layer,
                edit.operation,
                &edit.target_key,
                &edit.base_hash,
                &edit.content,
            ) else {
                continue;
            };
            let Ok(id) = Uuid::parse_str(key) else {
                continue;
            };
            // A copy of the old text must be gone, too.
            if copies(&in_store, old) >= copies(&in_base, old) {
                continue;
            }
            // A store can change the line ends and the white space at the start.
            let stored = as_stored(content);
            let hashes = [content_hash(content), content_hash(stored.trim())];
            if let Some(written_hash) = hashes.into_iter().find(|hash| has_new_copy(hash)) {
                hints.push(UpdateHint { id, written_hash });
            }
        }
        (base, hints)
    }

    /// Match the exported records with the base. A record that an edit changed
    /// keeps its ID. This also finds the final ID of each new record: the ID right
    /// after its write can change with a later edit and with the match.
    pub fn match_records(
        &mut self,
        prev: &[MemoryRecord],
        exported: Vec<MemoryRecord>,
    ) -> ReconcileOutcome {
        if !self.state.results.iter().any(StoredResult::is_open) {
            return reconcile(prev, exported);
        }
        let (base, hints) = self.matching(prev, &exported, &[]);
        let live: Vec<(Uuid, String)> = exported
            .iter()
            .map(|r| (r.id, content_hash(&r.content)))
            .collect();
        let mut outcome = reconcile_with_hints(&base, exported, &hints);
        outcome.stats.deleted += prev.len() - base.len();

        let in_base: HashSet<Uuid> = prev.iter().map(|r| r.id).collect();
        let open = || self.state.results.iter().filter(|r| r.is_open());
        let mut taken: HashSet<Uuid> = open()
            .filter(|r| r.operation == Operation::Update)
            .filter_map(StoredResult::record_id)
            .collect();
        for result in self.state.results.iter_mut().filter(|r| r.is_open()) {
            let (Operation::Create, Some(written)) = (result.operation, result.record_id()) else {
                continue;
            };
            let found = live
                .iter()
                .zip(&outcome.records)
                .filter(|((_, hash), record)| {
                    Some(hash) == result.written_hash.as_ref() && !taken.contains(&record.id)
                })
                .min_by_key(|((id, _), record)| (*id != written, in_base.contains(&record.id)));
            if let Some((_, record)) = found {
                taken.insert(record.id);
                result.target_key = Some(record.id.to_string());
            }
        }
        outcome
    }

    /// Compare each written edit with the archive that the sync pushes. `base` is
    /// the archive of the last sync. When it already shows an edit, an earlier sync
    /// carried the edit.
    pub fn check(&mut self, base: Layers<'_>, export: Layers<'_>) {
        for result in self.state.results.iter_mut().filter(|r| r.is_open()) {
            result.check = Some(if base.shows(result) {
                Check::Base
            } else if export.shows(result) {
                Check::Export
            } else {
                Check::Nowhere
            });
        }
    }

    /// Store the result of each checked edit. `sync` is the sync that carried the
    /// checked export, or `None` when there was nothing to push.
    pub fn settle(&mut self, sync: Option<&SyncRef>, progress: Progress) {
        let mut items = Vec::new();
        for result in self.state.results.iter_mut().filter(|r| r.is_open()) {
            match result.check {
                None => continue,
                Some(Check::Base) => {}
                Some(Check::Export) => result.sync = sync.cloned(),
                Some(Check::Nowhere) => {
                    result.status = EditStatus::Failed;
                    result.reason = Some(NOT_SHOWN.to_string());
                }
            }
            result.settled = true;
            items.push(item_of(result));
        }
        if items.is_empty() {
            return;
        }
        for item in items {
            self.add_item(item, progress);
        }
        if let Err(e) = self.save() {
            progress.emit(&format!("  ! {e:#}"));
        }
    }

    /// Send the settled results. The service ignores a second copy of a result.
    pub fn report(&mut self, client: &ApiClient, progress: Progress) {
        let reports: Vec<EditReport<'_>> = self
            .state
            .results
            .iter()
            .filter(|r| r.settled)
            .map(|r| EditReport {
                edit_id: r.edit_id,
                status: r.status,
                target_key: r.target_key.as_deref(),
                written_hash: r.written_hash.as_deref(),
                sync: r.sync.as_ref(),
                current_hash: r.current_hash.as_deref(),
                reason: r.reason.as_deref(),
            })
            .collect();
        if reports.is_empty() {
            return;
        }
        let answer = match client.send_edit_results(self.agent_id, &reports) {
            Ok(Some(answer)) => answer,
            // The service had curation before. Keep the results for it.
            Ok(None) => return,
            Err(e) => {
                progress.emit(&format!(
                    "  ! Could not report the results of {} edit(s): {e:#}. The next sync sends \
                     them again.",
                    reports.len()
                ));
                return;
            }
        };
        fault("after_report");
        for ignored in &answer.ignored {
            if ignored.reason != "already_recorded" {
                progress.emit(&format!(
                    "  ! The service ignored the result of edit {}: {}",
                    ignored.edit_id, ignored.reason
                ));
            }
        }
        let ignored = answer.ignored.iter().map(|i| &i.edit_id);
        let taken: HashSet<&Uuid> = answer.recorded.iter().chain(ignored).collect();
        let before = self.state.results.len();
        self.state
            .results
            .retain(|r| !(r.settled && taken.contains(&r.edit_id)));
        self.summary.reported += before - self.state.results.len();
        if let Err(e) = self.save() {
            progress.emit(&format!("  ! {e:#}"));
        }
    }

    /// The `edits` part of the sync result, and the files that the apply step
    /// wrote. `None`: the service gave no answer about edits.
    pub fn finish(self) -> (Option<EditsSummary>, Vec<WrittenFile>) {
        let any = self.asked || self.summary.reported > 0 || !self.summary.items.is_empty();
        let wrote = self
            .wrote
            .into_iter()
            .map(|(path, modified)| WrittenFile { path, modified })
            .collect();
        (any.then_some(self.summary), wrote)
    }

    fn result_of(&self, edit_id: Uuid) -> Option<&StoredResult> {
        self.state.results.iter().find(|r| r.edit_id == edit_id)
    }

    fn add_item(&mut self, item: EditItem, progress: Progress) {
        let (count, label) = match item.status {
            EditStatus::Applied => (&mut self.summary.applied, "applied"),
            EditStatus::NeedsReview => (&mut self.summary.needs_review, "needs review"),
            EditStatus::Failed => (&mut self.summary.failed, "failed"),
            EditStatus::Deferred => (&mut self.summary.deferred, "waits for the next sync"),
        };
        *count += 1;
        let reason = item.reason.iter().map(|r| format!(": {r}"));
        progress.emit(&format!(
            "  Edit {} {label}{}",
            item.edit_id,
            reason.collect::<String>()
        ));
        self.summary.items.push(item);
    }

    fn save(&self) -> Result<()> {
        save_state(&self.path, &self.state)
    }
}

/// A file that the apply step wrote.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct WrittenFile {
    pub path: PathBuf,
    /// The modification time after the write. `None`: the edit removed the file.
    pub modified: Option<SystemTime>,
}

fn item_of(result: &StoredResult) -> EditItem {
    EditItem {
        edit_id: result.edit_id,
        status: result.status,
        target_key: result.target_key.clone(),
        reason: result.reason.clone(),
    }
}

/// Get the approved edits after a head restore, and write them into the restored
/// store. The next sync pushes the change and reports the results. Returns how
/// many edits the store now holds for that sync.
pub(crate) fn apply_after_restore(
    client: &ApiClient,
    adapt: &dyn Adapter,
    binding: &AgentBinding,
    agent_id: Uuid,
    progress: Progress,
) -> Result<usize> {
    let mut edits = Edits::open(agent_id, progress)?;
    edits.fetch_and_apply(client, adapt, binding, progress);
    Ok(edits.state.results.iter().filter(|r| r.is_open()).count())
}

/// Whether approved edits wait for the agent. The watch loop asks this between two
/// syncs, without the lock of the agent.
pub(crate) fn edits_wait(agent_id: Uuid) -> Result<bool> {
    let client = ApiClient::from_config(&Config::load()?)?;
    let Some(pending) = client.pending_edits(agent_id)? else {
        return Ok(false);
    };
    if pending.edits.is_empty() {
        // Only `alf_status` reads this time, so an error does not matter. With
        // edits, the sync that gets them stores it.
        let _ = store_check_time(agent_id);
        return Ok(false);
    }
    Ok(true)
}

/// Write the time of a check into the state file, unless another process holds the
/// lock of the agent and can write the file now.
fn store_check_time(agent_id: Uuid) -> Result<()> {
    if let Some(_lock) = try_acquire(&lock_path(agent_id)?)? {
        let path = state_path(agent_id)?;
        let mut state = load_state(&path)?;
        state.last_checked_at = Some(Utc::now());
        save_state(&path, &state)?;
    }
    Ok(())
}

/// Stop the process at a named point, as a crash does. Only in a build with the
/// feature `fault-injection`.
#[cfg(feature = "fault-injection")]
pub(crate) fn fault(point: &str) {
    if std::env::var("ALF_EDITS_FAULT").is_ok_and(|v| v == point) {
        eprintln!("alf: ALF_EDITS_FAULT={point}, stopping (test seam)");
        std::process::exit(137); // 128 + SIGKILL(9)
    }
}

#[cfg(not(feature = "fault-injection"))]
pub(crate) fn fault(_point: &str) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::tests::{RestoreEnv, HOME_LOCK};
    use adapter_openclaw::OpenClawAdapter;
    use tempfile::TempDir;

    /// The watch loop needs each file that the edits wrote, with its time.
    #[test]
    fn the_written_files_have_the_time_of_the_write() {
        let _guard = HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = RestoreEnv::snapshot();
        let home = TempDir::new().unwrap();
        std::env::set_var("ALF_HOME", home.path());

        let ws = home.path().join("ws");
        fs::create_dir_all(ws.join("memory/curated")).unwrap();
        fs::write(ws.join("MEMORY.md"), "## One\nold\n").unwrap();
        fs::write(ws.join("memory/curated/x.md"), "a file").unwrap();
        fs::write(ws.join("SOUL.md"), "not changed").unwrap();
        let agent_id = Uuid::from_u128(6);
        let binding = OpenClawAdapter.discover_agents(&ws).unwrap().remove(0);
        let base = local_base_path(agent_id).unwrap();
        fs::create_dir_all(base.parent().unwrap()).unwrap();
        OpenClawAdapter
            .export_agent(&binding, agent_id, &base)
            .unwrap();
        let records = live_records(&OpenClawAdapter, &binding, agent_id).unwrap();
        let edit = |id, operation, old: &str, content: Option<&str>| Edit {
            id: Uuid::from_u128(id),
            layer: Layer::Memory,
            operation,
            target_key: records
                .iter()
                .find(|r| r.content.trim_end() == old)
                .map(|r| r.id.to_string()),
            content: content.map(str::to_string),
            content_hash: content.map(content_hash),
            base_hash: Some(content_hash(old)),
            note_for: None,
        };

        let mut edits = Edits::open(agent_id, Progress::stderr()).unwrap();
        let approved = vec![
            edit(1, Operation::Update, "## One\nold", Some("## One\nnew")),
            edit(2, Operation::Delete, "a file", None),
        ];
        edits.apply_all(&OpenClawAdapter, &binding, approved, Progress::stderr());
        assert_eq!(edits.state.results.len(), 2);

        let memory = ws.join("MEMORY.md");
        let modified = fs::metadata(&memory).unwrap().modified().unwrap();
        let (_, wrote) = edits.finish();
        assert_eq!(
            wrote,
            [
                WrittenFile {
                    path: memory,
                    modified: Some(modified),
                },
                WrittenFile {
                    path: ws.join("memory/curated/x.md"),
                    modified: None,
                },
            ]
        );
    }
}
