//! Edits of one memory row in the shared `brain.db`.
//!
//! ZeroClaw can run and write at the same time. Its connection is in WAL mode,
//! and each of its writes is one short statement
//! (`crates/zeroclaw-memory/src/sqlite.rs` of ZeroClaw 0.9.1). So each edit is
//! one `IMMEDIATE` transaction that reads the row again, compares it with the
//! edit, changes it, and reads it back. It rolls back when
//! [`adapter_generic::row_guard`] finds a change of any other row, of this
//! agent or of another one.
//!
//! The triggers of `brain.db` keep the full-text index current. The embedding
//! is the only other column that ZeroClaw computes from the text. Its embedding
//! cache is keyed by the text, so an old entry there does no harm.

use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use chrono::Local;
use rusqlite::types::Value;
use rusqlite::{params, Connection, DatabaseName, ErrorCode, OpenFlags, TransactionBehavior};
use uuid::Uuid;

use adapter_generic::row_guard::{write_row, TargetRow};
use alf_core::curation::files::check_target;
use alf_core::{content_hash, Edit, MemoryType, Operation, Outcome};

use crate::apply::{check_base, new_content};
use crate::brain_db;
use crate::export::bound_agent_id;
use crate::sqlite_extractor::{classify_category, row_alf_id};

/// The rows of one agent in `brain.db`.
pub(crate) struct AgentRows {
    pub(crate) install: PathBuf,
    /// The database, relative to the install folder.
    pub(crate) path: String,
    pub(crate) alf_agent_id: Uuid,
    pub(crate) alias: String,
    /// The `agents.id` of the binding.
    pub(crate) runtime_id: Option<String>,
    /// The database was locked for an earlier edit of this call. The other
    /// edits do not wait again.
    pub(crate) busy: Option<String>,
}

struct Row {
    id: String,
    key: String,
    content: String,
    category: String,
    superseded: bool,
    /// ZeroClaw 0.9.1 keeps the private memory of one person in rows with a
    /// `principal_id`.
    private: bool,
}

impl Row {
    /// Why alf must not change the row.
    fn refusal(&self) -> Option<String> {
        if classify_category(&self.category) == MemoryType::Episodic {
            return Some(format!(
                "the memory has the category `{}`: alf does not change episodic records",
                self.category
            ));
        }
        self.private.then(|| {
            "the memory is private to one person in ZeroClaw: alf does not change it".to_string()
        })
    }
}

impl AgentRows {
    /// Update or delete the row with the record ID `key`. Returns `None` when
    /// the agent has no such row.
    pub(crate) fn change(&mut self, edit: &Edit, key: &str) -> Result<Option<Outcome>> {
        self.guard(|rows| rows.try_change(edit, key))
    }

    /// Insert a row with the text `content`.
    pub(crate) fn create(&mut self, edit: &Edit, content: &str) -> Result<Outcome> {
        let outcome = self.guard(|rows| rows.try_create(edit.id, content).map(Some))?;
        outcome.context("no outcome of a create")
    }

    fn guard(
        &mut self,
        write: impl FnOnce(&Self) -> Result<Option<Outcome>>,
    ) -> Result<Option<Outcome>> {
        if self.busy.is_none() {
            match write(self).with_context(|| format!("the database {}", self.path)) {
                Err(e) if is_busy(&e) => self.busy = Some(format!("{e:#}")),
                result => return result,
            }
        }
        Ok(self.busy.clone().map(|reason| Outcome::Deferred { reason }))
    }

    fn try_change(&self, edit: &Edit, key: &str) -> Result<Option<Outcome>> {
        // First with a read-only connection: an edit that alf refuses must not
        // open the database for a write.
        let reader = self.open(OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let Some(row) = self.find(&reader, key)? else {
            return Ok(None);
        };
        if let Some(outcome) = check_row(edit, key, &row)? {
            return Ok(Some(outcome));
        }
        drop(reader);

        let mut writer = self.open_to_write()?;
        let transaction = writer.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(row) = self.find(&transaction, key)? else {
            return Ok(None);
        };
        if let Some(outcome) = check_row(edit, key, &row)? {
            return Ok(Some(outcome));
        }
        let written_hash = match edit.operation {
            Operation::Update => {
                let new = new_content(edit)?;
                write_row(
                    &transaction,
                    target(&row.id),
                    edit.operation,
                    "UPDATE OR ABORT memories SET content = ?1, updated_at = ?2, embedding = NULL \
                     WHERE id = ?3 COLLATE BINARY",
                    params![new, now(), row.id],
                )?;
                self.check_stored(&transaction, key, new)?;
                Some(content_hash(new))
            }
            _ => {
                write_row(
                    &transaction,
                    target(&row.id),
                    edit.operation,
                    "DELETE FROM memories WHERE id = ?1 COLLATE BINARY",
                    params![row.id],
                )?;
                None
            }
        };
        transaction.commit()?;
        drop(writer);
        Ok(Some(Outcome::Applied {
            target_key: key.to_string(),
            written_hash,
            wrote: self.files(),
        }))
    }

    fn try_create(&self, edit_id: Uuid, content: &str) -> Result<Outcome> {
        let id = edit_id.to_string();
        let memory_key = format!("curated-{id}");
        let reader = self.open(OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        if let Some(outcome) = self.find_new(&reader, &memory_key, content)? {
            return Ok(outcome);
        }
        drop(reader);

        let mut writer = self.open_to_write()?;
        let transaction = writer.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(outcome) = self.find_new(&transaction, &memory_key, content)? {
            return Ok(outcome);
        }
        let agents = brain_db::read_agents(&transaction)?;
        let agent_id = bound_agent_id(&agents, &self.alias, self.runtime_id.as_deref())
            .filter(|id| agents.iter().any(|(known, _)| known == id));
        let Some(agent_id) = agent_id else {
            bail!(
                "it does not know the agent `{}` yet: ZeroClaw adds an agent when it first uses \
                 its memory",
                self.alias
            );
        };
        let now = now();
        // The defaults of the table give the other columns the values that
        // ZeroClaw writes for a new memory.
        write_row(
            &transaction,
            target(&id),
            Operation::Create,
            "INSERT OR ABORT INTO memories \
             (id, key, content, category, created_at, updated_at, agent_id) \
             VALUES (?1, ?2, ?3, 'core', ?4, ?4, ?5)",
            params![id, memory_key, content, now, agent_id],
        )?;
        let key = self.record_id(&id);
        self.check_stored(&transaction, &key, content)?;
        transaction.commit()?;
        drop(writer);
        Ok(Outcome::Applied {
            target_key: key,
            written_hash: Some(content_hash(content)),
            wrote: self.files(),
        })
    }

    fn open(&self, flags: OpenFlags) -> Result<Connection> {
        for suffix in SUFFIXES {
            check_target(&self.install, &format!("{}{suffix}", self.path))?;
        }
        // The connection waits 5 s for a lock, the default of `rusqlite`.
        // ZeroClaw waits as long for the lock of alf.
        Ok(Connection::open_with_flags(
            self.install.join(&self.path),
            flags,
        )?)
    }

    fn open_to_write(&self) -> Result<Connection> {
        let mode = std::fs::metadata(self.install.join(&self.path))?.permissions();
        let writer = self.open(OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        // SQLite opens a file that it cannot write as read-only, with no error.
        if mode.readonly() || writer.is_readonly(DatabaseName::Main)? {
            bail!("alf does not write it: it is read-only");
        }
        writer.pragma_update(None, "foreign_keys", true)?;
        Ok(writer)
    }

    /// The database and its sidecar files.
    fn files(&self) -> Vec<PathBuf> {
        SUFFIXES
            .iter()
            .map(|suffix| self.install.join(format!("{}{suffix}", self.path)))
            .filter(|file| file.exists())
            .collect()
    }

    fn record_id(&self, native_id: &str) -> String {
        row_alf_id(native_id, self.alf_agent_id).to_string()
    }

    /// The rows of this agent, as the export selects them.
    fn rows(&self, conn: &Connection) -> Result<Vec<Row>> {
        let agents = brain_db::read_agents(conn)?;
        let Some(agent_id) = bound_agent_id(&agents, &self.alias, self.runtime_id.as_deref())
        else {
            return Ok(Vec::new());
        };
        // ZeroClaw 0.8.2 has no such column.
        let has_private = conn
            .prepare("SELECT 1 FROM pragma_table_info('memories') WHERE name = 'principal_id'")?
            .exists([])?;
        let private = match has_private {
            true => "principal_id IS NOT NULL",
            false => "0",
        };
        let mut statement = conn.prepare(&format!(
            "SELECT id, key, content, category, coalesce(superseded_by, '') <> '', {private} \
             FROM memories WHERE agent_id = ?1"
        ))?;
        let rows = statement
            .query_map([agent_id], |row| {
                Ok(Row {
                    id: row.get(0)?,
                    key: row.get(1)?,
                    content: row.get(2)?,
                    category: row.get(3)?,
                    superseded: row.get(4)?,
                    private: row.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    fn find(&self, conn: &Connection, key: &str) -> Result<Option<Row>> {
        let mut rows = self.rows(conn)?.into_iter();
        Ok(rows.find(|row| self.record_id(&row.id) == key))
    }

    /// The outcome of a create whose text a row already holds. A row that
    /// ZeroClaw hides from the agent, or that is episodic, does not count.
    fn find_new(
        &self,
        conn: &Connection,
        memory_key: &str,
        content: &str,
    ) -> Result<Option<Outcome>> {
        let wanted = content_hash(content);
        let rows = self.rows(conn)?;
        let holds = |row: &&Row| {
            !row.superseded && row.refusal().is_none() && content_hash(&row.content) == wanted
        };
        if let Some(row) = rows.iter().find(holds) {
            return Ok(Some(Outcome::AlreadyApplied {
                target_key: self.record_id(&row.id),
                written_hash: Some(wanted),
            }));
        }
        if rows.iter().any(|row| row.key == memory_key) {
            bail!("the memory {memory_key} exists already, and it changed since");
        }
        Ok(None)
    }

    /// Fails when the row `key` of this agent does not hold exactly `content`.
    fn check_stored(&self, conn: &Connection, key: &str, content: &str) -> Result<()> {
        match self.find(conn, key)? {
            Some(row) if row.content == content => Ok(()),
            _ => bail!("the table \"memories\" does not store the new text unchanged"),
        }
    }
}

const SUFFIXES: [&str; 4] = ["", "-wal", "-shm", "-journal"];

fn target(id: &str) -> TargetRow<'static> {
    TargetRow {
        table: "memories",
        id_column: "id",
        id: Some(Value::Text(id.to_string())),
    }
}

/// The time in the format of ZeroClaw. It sorts these texts, so the format must
/// be the same.
fn now() -> String {
    Local::now().to_rfc3339()
}

/// Compare the edit with its row. Returns the outcome when there is nothing to
/// write.
fn check_row(edit: &Edit, key: &str, row: &Row) -> Result<Option<Outcome>> {
    if let Some(refusal) = row.refusal() {
        bail!("{refusal}");
    }
    let new = match edit.operation {
        Operation::Update => Some(content_hash(new_content(edit)?)),
        _ => None,
    };
    let outcome = check_base(edit, key, &row.content, new.as_ref());
    if outcome.is_none() && new.is_some() && row.superseded {
        bail!(
            "ZeroClaw replaced this memory with a newer one, so the agent would not see the edit"
        );
    }
    Ok(outcome)
}

/// Whether the error means that another program has the database locked.
fn is_busy(error: &anyhow::Error) -> bool {
    error
        .chain()
        .filter_map(|cause| cause.downcast_ref::<rusqlite::Error>())
        .filter_map(rusqlite::Error::sqlite_error_code)
        .any(|code| matches!(code, ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked))
}
