//! Edits of one row of a `sqlite_rows` source.
//!
//! The agent can use the database at any time. Each write is one `IMMEDIATE`
//! transaction that reads the row again, compares it with the edit, changes it,
//! and reads it back. It rolls back when the export would not show the edit, or
//! when [`crate::row_guard`] finds a change of another row. A database that stays locked for
//! longer than the timeout of [`open`] gives [`Outcome::Deferred`].

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use rusqlite::types::Value;
use rusqlite::{params, Connection, DatabaseName, ErrorCode, OpenFlags, TransactionBehavior};
use uuid::Uuid;

use alf_core::curation::files::check_target;
use alf_core::{content_hash, Edit, Operation, Outcome};

use crate::apply::{check_base, new_content, refusal_of};
use crate::export::GENERIC_NS;
use crate::map::{MemorySourceSpec, SqliteSpec};
use crate::row_guard::{write_row, TargetRow};
use crate::sqlite::{open, row_id, table_exists, value_to_string};

/// One database file and the table that the map reads.
pub(crate) struct Database {
    workspace: PathBuf,
    /// Relative to the workspace.
    pub(crate) path: String,
    agent_id: Uuid,
    source_id: String,
    spec: SqliteSpec,
    /// Why alf must not change the rows.
    refusal: Option<String>,
    /// The database was locked for an earlier edit of this call. The other
    /// edits do not wait again.
    busy: bool,
}

/// The stored values of one row.
struct Row {
    id: Value,
    content: Value,
}

impl Database {
    pub(crate) fn new(
        workspace: &Path,
        agent_id: Uuid,
        src: &MemorySourceSpec,
        path: String,
    ) -> Result<Self> {
        Ok(Self {
            workspace: workspace.to_path_buf(),
            path,
            agent_id,
            source_id: src.id.clone(),
            spec: src
                .sqlite
                .clone()
                .context("sqlite source missing its `sqlite` block")?,
            refusal: refusal_of(src),
            busy: false,
        })
    }

    /// Update or delete the row with the record ID `key`. Returns `None` when
    /// the table has no such row.
    pub(crate) fn change(&mut self, edit: &Edit, key: &str) -> Result<Option<Outcome>> {
        self.guard(|database| database.try_change(edit, key))
    }

    /// Insert a row with the text `content`.
    pub(crate) fn create(&mut self, edit_id: Uuid, content: &str) -> Result<Outcome> {
        self.guard(|database| database.try_create(edit_id, content))
    }

    fn guard<T>(&mut self, write: impl FnOnce(&Self) -> Result<T>) -> Result<T> {
        if self.busy {
            return Err(Busy.into());
        }
        let result = write(self).with_context(|| format!("the database {}", self.path));
        self.busy = result.as_ref().is_err_and(is_busy);
        result
    }

    fn try_change(&self, edit: &Edit, key: &str) -> Result<Option<Outcome>> {
        // First with a read-only connection: an edit that alf refuses must not
        // open the database for a write.
        let reader = self.open(OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let Some(row) = self.find(&reader, key)? else {
            return Ok(None);
        };
        if let Some(refusal) = &self.refusal {
            bail!("{refusal}");
        }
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
        let SqliteSpec {
            table,
            id_column,
            content_column,
            embedding_column,
            ..
        } = &self.spec;
        let target = TargetRow {
            table,
            id_column,
            id: Some(row.id.clone()),
        };
        // `OR ABORT` wins over an `ON CONFLICT` clause of the table, which could
        // remove another row.
        let written_hash = match edit.operation {
            Operation::Update => {
                let new = new_content(edit)?;
                let embedding = match embedding_column {
                    Some(column) => format!(", \"{column}\" = NULL"),
                    None => String::new(),
                };
                write_row(
                    &transaction,
                    target,
                    edit.operation,
                    &format!(
                        "UPDATE OR ABORT \"{table}\" SET \"{content_column}\" = ?1{embedding} \
                         WHERE \"{id_column}\" = ?2 COLLATE BINARY"
                    ),
                    params![new, row.id],
                )?;
                self.check_stored(&transaction, key, new)?;
                Some(content_hash(new))
            }
            _ => {
                write_row(
                    &transaction,
                    target,
                    edit.operation,
                    &format!("DELETE FROM \"{table}\" WHERE \"{id_column}\" = ?1 COLLATE BINARY"),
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
        let reader = self.open(OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let generated_id = self.check_new_row(&reader)?;
        if let Some(outcome) = self.find_content(&reader, content)? {
            return Ok(outcome);
        }
        drop(reader);

        let mut writer = self.open_to_write()?;
        let transaction = writer.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(outcome) = self.find_content(&transaction, content)? {
            return Ok(outcome);
        }
        let SqliteSpec {
            table,
            id_column,
            content_column,
            ..
        } = &self.spec;
        let id = (!generated_id).then(|| edit_id.to_string());
        let target = TargetRow {
            table,
            id_column,
            id: id.clone().map(Value::Text),
        };
        let new_id = match id {
            None => write_row(
                &transaction,
                target,
                Operation::Create,
                &format!("INSERT OR ABORT INTO \"{table}\" (\"{content_column}\") VALUES (?1)"),
                params![content],
            ),
            Some(id) => write_row(
                &transaction,
                target,
                Operation::Create,
                &format!(
                    "INSERT OR ABORT INTO \"{table}\" (\"{id_column}\", \"{content_column}\") \
                     VALUES (?1, ?2)"
                ),
                params![id, content],
            ),
        }?;
        let key = self.key(&value_to_string(new_id));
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
            check_target(&self.workspace, &format!("{}{suffix}", self.path))?;
        }
        open(&self.workspace.join(&self.path), flags)
    }

    fn open_to_write(&self) -> Result<Connection> {
        let mode = std::fs::metadata(self.workspace.join(&self.path))?.permissions();
        let writer = self.open(OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        // SQLite opens a file that it cannot write as read-only, with no error.
        if mode.readonly() || writer.is_readonly(DatabaseName::Main)? {
            bail!("alf does not write it: it is read-only");
        }
        // Without this, a delete can leave rows that refer to the removed row.
        writer.pragma_update(None, "foreign_keys", true)?;
        Ok(writer)
    }

    /// The database and its sidecar files.
    fn files(&self) -> Vec<PathBuf> {
        SUFFIXES
            .iter()
            .map(|suffix| self.workspace.join(format!("{}{suffix}", self.path)))
            .filter(|file| file.exists())
            .collect()
    }

    fn key(&self, id: &str) -> String {
        row_id(
            &GENERIC_NS,
            self.agent_id,
            &self.path,
            &self.source_id,
            &self.spec.table,
            id,
        )
        .to_string()
    }

    /// The rows that the export reads. A record ID is a hash, so a search has to
    /// read each row.
    fn first_row(&self, conn: &Connection, matches: impl Fn(&Row) -> bool) -> Result<Option<Row>> {
        let SqliteSpec {
            table,
            id_column,
            content_column,
            ..
        } = &self.spec;
        if !table_exists(conn, table)? {
            return Ok(None);
        }
        let mut statement = conn.prepare(&format!(
            "SELECT \"{id_column}\", \"{content_column}\" FROM \"{table}\" ORDER BY \"{id_column}\""
        ))?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let row = Row {
                id: row.get(0)?,
                content: row.get(1)?,
            };
            if matches(&row) {
                return Ok(Some(row));
            }
        }
        Ok(None)
    }

    fn find(&self, conn: &Connection, key: &str) -> Result<Option<Row>> {
        self.first_row(conn, |row| {
            self.key(&value_to_string(row.id.clone())) == key
        })
    }

    /// The outcome of a create whose text a row already holds.
    fn find_content(&self, conn: &Connection, content: &str) -> Result<Option<Outcome>> {
        let wanted = content_hash(content);
        let found = self.first_row(conn, |row| {
            content_hash(&value_to_string(row.content.clone())) == wanted
        })?;
        Ok(found.map(|row| Outcome::AlreadyApplied {
            target_key: self.key(&value_to_string(row.id)),
            written_hash: Some(wanted),
        }))
    }

    /// Fails when the row `key` does not hold exactly `content`, as text.
    fn check_stored(&self, conn: &Connection, key: &str, content: &str) -> Result<()> {
        match self.find(conn, key)? {
            Some(row) if row.content == Value::Text(content.to_string()) => Ok(()),
            _ => bail!(
                "the table \"{}\" does not store the new text unchanged",
                self.spec.table
            ),
        }
    }

    /// Fails when alf cannot give a new row an ID. Returns `true` when SQLite
    /// makes the ID, and `false` when the ID is the ID of the edit.
    fn check_new_row(&self, conn: &Connection) -> Result<bool> {
        let SqliteSpec {
            table,
            id_column,
            content_column,
            ..
        } = &self.spec;
        let kind: Option<String> = conn
            .prepare("SELECT type FROM pragma_table_list WHERE schema = 'main' AND name = ?1")?
            .query_map([table], |row| row.get(0))?
            .next()
            .transpose()?;
        if kind.as_deref() != Some("table") {
            bail!("it has no ordinary table \"{table}\"");
        }
        // Name, declared type, and place in the primary key (0: none).
        let columns: Vec<(String, String, u32)> = conn
            .prepare("SELECT name, upper(type), pk FROM pragma_table_info(?1)")?
            .query_map([table], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        if columns.iter().any(|(name, declared, _)| {
            name.eq_ignore_ascii_case(content_column) && declared.contains("BLOB")
        }) {
            bail!("the column \"{content_column}\" holds no text");
        }
        let primary_key: Vec<_> = columns.iter().filter(|(_, _, pk)| *pk > 0).collect();
        let declared_type = match &primary_key[..] {
            [(name, declared, _)] if name.eq_ignore_ascii_case(id_column) => declared,
            _ => bail!(
                "alf adds a row only when the id_column \"{id_column}\" is the primary key of \
                 the table \"{table}\", alone"
            ),
        };
        if declared_type == "INTEGER" {
            return Ok(true);
        }
        // The rule of SQLite for a text column.
        if ["CHAR", "CLOB", "TEXT"]
            .iter()
            .any(|name| declared_type.contains(name))
            && !declared_type.contains("INT")
        {
            return Ok(false);
        }
        bail!(
            "alf cannot make an ID for the column \"{id_column}\" of the type `{declared_type}`: \
             it must be INTEGER or TEXT"
        )
    }
}

const SUFFIXES: [&str; 4] = ["", "-wal", "-shm", "-journal"];

/// Compare the edit with its row. Returns the outcome when there is nothing to
/// write.
fn check_row(edit: &Edit, key: &str, row: &Row) -> Result<Option<Outcome>> {
    let new = match edit.operation {
        Operation::Update => Some(content_hash(new_content(edit)?)),
        _ => None,
    };
    let current = value_to_string(row.content.clone());
    let outcome = check_base(edit, key, &current, new.as_ref());
    if outcome.is_none() && new.is_some() && !matches!(row.content, Value::Text(_) | Value::Null) {
        bail!("the content of the row is not text");
    }
    Ok(outcome)
}

/// The error of an edit after the database was locked for an earlier edit.
#[derive(Debug)]
struct Busy;

impl std::fmt::Display for Busy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the database is locked")
    }
}

impl std::error::Error for Busy {}

/// Whether the error means that another program has the database locked.
pub(crate) fn is_busy(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.is::<Busy>()
            || cause
                .downcast_ref::<rusqlite::Error>()
                .and_then(rusqlite::Error::sqlite_error_code)
                .is_some_and(|code| {
                    matches!(code, ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
                })
    })
}
