//! Schema steps per owner. Each owner's tables are an ordered list of SQL steps, and a database
//! records which steps ran. Nothing compares SQL text: only owners and step numbers are recorded.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use rusqlite::{Connection, TransactionBehavior, params};

use crate::Error;

/// The record of the steps that ran. It is created with the file, before any owner's step.
pub(crate) const RECORD: &str = "CREATE TABLE schema_steps (
    owner TEXT NOT NULL,
    step INTEGER NOT NULL CHECK (step > 0),
    PRIMARY KEY (owner, step)
) STRICT, WITHOUT ROWID;
";
/// The store's own tables: its identity, the change journal and the replay receipts. They run
/// before every other owner's steps.
const STORE: Schema = Schema::new("store", &[include_str!("schema.sql")]);

/// One owner's tables: an ordered list of SQL steps. A step that has shipped is never edited;
/// a later change to a table is a new step at the end of its owner's list.
#[derive(Clone)]
pub struct Schema {
    pub owner: &'static str,
    pub steps: &'static [&'static str],
    pub functions: Option<SqlFunctions>,
}

impl Schema {
    pub const fn new(owner: &'static str, steps: &'static [&'static str]) -> Self {
        Self {
            owner,
            steps,
            functions: None,
        }
    }

    pub fn with_functions(self, functions: SqlFunctions) -> Self {
        Self {
            functions: Some(functions),
            ..self
        }
    }
}

/// SQL functions an owner's views and queries call, registered on the writer and the reader.
pub type SqlFunctions = Arc<dyn Fn(&Connection) -> rusqlite::Result<()> + Send + Sync>;

/// Creates `schema_steps`, then runs the store's own step and every owner's steps in order on
/// `connection`, recording each, in one transaction.
pub(crate) fn create(connection: &mut Connection, schemas: &[Schema]) -> Result<(), Error> {
    rebuilding(connection, schemas, |tx| Ok(tx.execute_batch(RECORD)?))
}

/// Refuses a file this build cannot read: one without the record (made before schema steps),
/// or one that records an owner this build does not have or a step past the end of its list,
/// which a newer build made.
pub(crate) fn check(connection: &Connection, schemas: &[Schema], path: &Path) -> Result<(), Error> {
    let known = |owner: &str, step: i64| {
        std::iter::once(&STORE)
            .chain(schemas)
            .any(|schema| schema.owner == owner && (1..=schema.steps.len() as i64).contains(&step))
    };
    match recorded(connection)? {
        Some(rows) if rows.iter().all(|(owner, step)| known(owner, *step)) => Ok(()),
        _ => Err(Error::OtherBuild(path.into())),
    }
}

/// Runs every step the file has not recorded, owner by owner in list order, in one IMMEDIATE
/// transaction. Refuses what `check` refuses, and one failure rolls every step back.
pub(crate) fn run_pending(
    connection: &mut Connection,
    schemas: &[Schema],
    path: &Path,
) -> Result<(), Error> {
    rebuilding(connection, schemas, |tx| check(tx, schemas, path))
}

/// Every recorded owner and step in order, or `None` when the file has no record.
pub(crate) fn recorded(connection: &Connection) -> rusqlite::Result<Option<Vec<(String, i64)>>> {
    let exists = connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'schema_steps')",
        [],
        |row| row.get::<_, bool>(0),
    )?;
    if !exists {
        return Ok(None);
    }
    let mut statement =
        connection.prepare("SELECT owner, step FROM schema_steps ORDER BY owner, step")?;
    let rows = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Some(rows))
}

/// Runs each step of `schemas` that is not recorded, in order, and records it.
pub(crate) fn run_missing<'a>(
    connection: &Connection,
    schemas: impl IntoIterator<Item = &'a Schema>,
) -> rusqlite::Result<()> {
    for schema in schemas {
        for (index, step) in schema.steps.iter().enumerate() {
            let number = index as i64 + 1;
            let done = connection.query_row(
                "SELECT EXISTS (SELECT 1 FROM schema_steps WHERE owner = ?1 AND step = ?2)",
                params![schema.owner, number],
                |row| row.get::<_, bool>(0),
            )?;
            if !done {
                connection.execute_batch(step)?;
                connection.execute(
                    "INSERT INTO schema_steps(owner, step) VALUES (?1, ?2)",
                    params![schema.owner, number],
                )?;
            }
        }
    }
    Ok(())
}

/// Runs `first`, then every step of `schemas` not recorded yet, in one IMMEDIATE transaction in
/// the way SQLite documents for building a table again (its "making other kinds of table schema
/// changes"): with foreign keys off, so dropping a table that others reference deletes nothing,
/// and with the legacy rename, so a view or a trigger that names the table keeps the name for
/// the table built in its place. When a step runs, the rows that break a foreign key are counted
/// per table before and after: a table with more of them after rolls the steps back, and a row
/// that broke one before the steps ran is not theirs and is left as it was. Both settings are
/// restored afterwards, whatever the result.
fn rebuilding(
    connection: &mut Connection,
    schemas: &[Schema],
    first: impl FnOnce(&Connection) -> Result<(), Error>,
) -> Result<(), Error> {
    connection.execute_batch("PRAGMA foreign_keys = OFF; PRAGMA legacy_alter_table = ON;")?;
    let result = (|| {
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        first(&tx)?;
        let before = pending(&tx, std::iter::once(&STORE).chain(schemas))?
            .then(|| broken(&tx))
            .transpose()?;
        run_missing(&tx, std::iter::once(&STORE).chain(schemas))?;
        if let Some(before) = before
            && broken(&tx)?
                .iter()
                .any(|(table, count)| before.get(table).is_none_or(|was| count > was))
        {
            return Err(Error::Internal);
        }
        tx.commit()?;
        Ok(())
    })();
    connection.execute_batch("PRAGMA legacy_alter_table = OFF; PRAGMA foreign_keys = ON;")?;
    result
}

/// Whether a step of `schemas` is not recorded yet.
fn pending<'a>(
    connection: &Connection,
    schemas: impl IntoIterator<Item = &'a Schema>,
) -> rusqlite::Result<bool> {
    for schema in schemas {
        let done: i64 = connection.query_row(
            "SELECT count(*) FROM schema_steps WHERE owner = ?1",
            [schema.owner],
            |row| row.get(0),
        )?;
        if usize::try_from(done).is_ok_and(|done| done < schema.steps.len()) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// How many rows of each table break a foreign key.
fn broken(connection: &Connection) -> rusqlite::Result<HashMap<String, u64>> {
    let mut counts = HashMap::new();
    let mut statement = connection.prepare("PRAGMA foreign_key_check")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        *counts.entry(row.get::<_, String>(0)?).or_insert(0) += 1;
    }
    Ok(counts)
}
