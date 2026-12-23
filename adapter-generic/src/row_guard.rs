//! Write one row of a live SQLite table, and prove that nothing else changed.
//!
//! A trigger or a foreign key can change more rows than the statement names.
//! [`write_row`] permits a change of the target row itself, and of the tables
//! that SQLite keeps for a virtual table, such as a full-text index. It does not
//! read the SQL text of a trigger:
//!
//! 1. The authorizer of SQLite names each table that the compiled statement can
//!    write, with its triggers, its foreign key actions, and the statements that
//!    a virtual table runs.
//! 2. `pragma_table_list` gives the type of each of these tables. The types
//!    `virtual` and `shadow` are permitted.
//! 3. For each other table, a digest of all its rows before and after the write
//!    must be equal. The digest leaves out the target row.
//!
//! SQLite itself keeps the counter of an `AUTOINCREMENT` key in
//! `sqlite_sequence`. The authorizer does not name that write, so it is permitted.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use anyhow::{bail, Context, Result};
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::types::{Value, ValueRef};
use rusqlite::{Connection, Params};

use alf_core::ids::sha256_hex;
use alf_core::Operation;

/// The row that a statement writes. The caller quotes the same names in its SQL.
pub struct TargetRow<'a> {
    pub table: &'a str,
    pub id_column: &'a str,
    /// The value of `id_column`. `None` for a new row when SQLite makes the value
    /// of an `INTEGER PRIMARY KEY`.
    pub id: Option<Value>,
}

/// Run `sql`, which does `operation` on the row `target`. Fails when it changes
/// any other row, except in a virtual table or its shadow tables. Call it inside
/// a transaction and roll back when it fails. Returns the value of `id_column`.
pub fn write_row(
    conn: &Connection,
    target: TargetRow<'_>,
    operation: Operation,
    sql: &str,
    params: impl Params,
) -> Result<Value> {
    let types = table_types(conn)?;
    if types.get(target.table).map(String::as_str) == Some("shadow") {
        bail!("the table \"{}\" belongs to a virtual table", target.table);
    }

    let written = Arc::new(Mutex::new(BTreeSet::new()));
    let record = Arc::clone(&written);
    conn.authorizer(Some(move |context: AuthContext<'_>| {
        if let AuthAction::Insert { table_name }
        | AuthAction::Update { table_name, .. }
        | AuthAction::Delete { table_name } = context.action
        {
            record
                .lock()
                .expect("no panic holds the lock")
                .insert(table_name.to_string());
        }
        Authorization::Allow
    }));
    let result = run(conn, target, operation, sql, params, &types, &written);
    conn.authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
    result
}

fn run(
    conn: &Connection,
    target: TargetRow<'_>,
    operation: Operation,
    sql: &str,
    params: impl Params,
    types: &BTreeMap<String, String>,
    written: &Mutex<BTreeSet<String>>,
) -> Result<Value> {
    // The tables whose rows need a proof, without the table of the target.
    let others = || -> Vec<String> {
        let written = written.lock().expect("no panic holds the lock");
        written
            .iter()
            .filter(|table| table.as_str() != target.table)
            .filter(|table| {
                let kind = types.get(*table).map(String::as_str);
                !matches!(kind, Some("virtual" | "shadow"))
            })
            .cloned()
            .collect()
    };

    let mut statement = conn.prepare(sql)?;
    let checked = others();
    let digests = checked
        .iter()
        .map(|table| Ok(digest(conn, table, None)?.0))
        .collect::<Result<Vec<_>>>()?;
    let old_id = target.id.clone().unwrap_or(Value::Null);
    let (rows, _) = digest(conn, target.table, Some((target.id_column, &old_id)))?;

    let changed = statement.execute(params)?;
    if changed != 1 {
        bail!("the edit would change {changed} rows and not one");
    }

    let id = target
        .id
        .unwrap_or_else(|| Value::Integer(conn.last_insert_rowid()));
    let (rows_after, found) = digest(conn, target.table, Some((target.id_column, &id)))?;
    let expected = u64::from(operation != Operation::Delete);
    if found != expected {
        bail!(
            "the table \"{}\" would have {found} rows with the key of the edit and not {expected}",
            target.table
        );
    }
    if rows_after != rows {
        bail!(
            "a trigger or a foreign key would change other rows of the table \"{}\"",
            target.table
        );
    }
    for (table, before) in checked.iter().zip(&digests) {
        if digest(conn, table, None)?.0 != *before {
            bail!("a trigger or a foreign key would change the table \"{table}\"");
        }
    }
    // A virtual table can run its own statements during the write.
    if let Some(table) = others().iter().find(|table| !checked.contains(table)) {
        bail!("a virtual table would change the table \"{table}\"");
    }
    Ok(id)
}

/// The type of each table: `table`, `view`, `virtual`, or `shadow`.
fn table_types(conn: &Connection) -> Result<BTreeMap<String, String>> {
    Ok(conn
        .prepare("SELECT name, type FROM pragma_table_list WHERE schema = 'main'")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

/// A digest of the rows of `table`, and the number of rows that it leaves out:
/// the rows with the value `except.1` in the column `except.0`.
fn digest(conn: &Connection, table: &str, except: Option<(&str, &Value)>) -> Result<(String, u64)> {
    let quoted = |name: &str| format!("\"{}\"", name.replace('"', "\"\""));
    let (left_out, value) = match except {
        Some((column, value)) => (format!("{} IS ?1 COLLATE BINARY", quoted(column)), value),
        None => ("?1".to_string(), &Value::Null),
    };
    let table = quoted(table);
    // `SELECT *` does not show the rowid. A table WITHOUT ROWID has none.
    let mut statement = conn
        .prepare(&format!("SELECT {left_out}, _rowid_, * FROM {table}"))
        .or_else(|_| conn.prepare(&format!("SELECT {left_out}, NULL, * FROM {table}")))
        .with_context(|| format!("cannot read the table {table}"))?;
    let columns = statement.column_count();
    let mut rows = statement.query([value])?;
    let mut digest = String::new();
    let mut count = 0;
    while let Some(row) = rows.next()? {
        if row.get::<_, Option<bool>>(0)? == Some(true) {
            count += 1;
            continue;
        }
        let mut bytes = std::mem::take(&mut digest).into_bytes();
        for index in 1..columns {
            encode(row.get_ref(index)?, &mut bytes);
        }
        digest = sha256_hex(&bytes);
    }
    Ok((digest, count))
}

/// Append the type, the length, and the bytes of `value`.
fn encode(value: ValueRef<'_>, bytes: &mut Vec<u8>) {
    let number;
    let (kind, data): (u8, &[u8]) = match value {
        ValueRef::Null => (0, &[]),
        ValueRef::Integer(i) => {
            number = i.to_le_bytes();
            (1, &number)
        }
        ValueRef::Real(f) => {
            number = f.to_le_bytes();
            (2, &number)
        }
        ValueRef::Text(text) => (3, text),
        ValueRef::Blob(blob) => (4, blob),
    };
    bytes.push(kind);
    bytes.extend((data.len() as u64).to_le_bytes());
    bytes.extend(data);
}
