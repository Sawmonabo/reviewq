//! Creating, inspecting and verifying the main database file, and each connection's settings.

use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, Read, Seek};
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use reviewq_utils::fs::AbsolutePath;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use uuid::Uuid;

use super::wal;
use crate::Error;
use crate::files::{DataDir, create_private};
use crate::hosts::claude::watch::{self, CompanionWatch};
use crate::schema::{self, Schema};

/// The one step of the interim owner `sqlite`: every feature's tables, in today's order, and
/// the feature counters' one row.
const SQLITE_STEPS: &[&str] = &[concat!(
    include_str!("../schema/reviews.sql"),
    "\n",
    include_str!("../schema/reports.sql"),
    "\n",
    include_str!("../schema/notifications.sql"),
    "\n\n",
    include_str!("../schema/decisions.sql"),
    "\n",
    include_str!("../schema/actions.sql"),
    "\n",
    include_str!("../schema/followups.sql"),
    "\n",
    include_str!("../schema/workflow_receipts.sql"),
    "\n",
    include_str!("../schema/recovery.sql"),
    "\n",
    include_str!("../schema/history_index.sql"),
    "\n",
    include_str!("../schema/settings.sql"),
    "\n",
    include_str!("../schema/sources.sql"),
    include_str!("../schema/source_history.sql"),
    "\n",
    include_str!("../schema/launches.sql"),
    "\n",
    include_str!("../schema/claude.sql"),
    "\n",
    include_str!("../schema/ledger.sql"),
    "\n",
    include_str!("../schema/projection_evidence.sql"),
    "\n",
    include_str!("../schema/queue.sql"),
    "\n",
    include_str!("../schema/questions.sql"),
    "\nINSERT INTO service_state(singleton) VALUES (1);\n",
)];
const APPLICATION_ID: i64 = 0x5256_5132;
const BUSY_TIMEOUT: Duration = Duration::from_secs(2);
const READ_FLAGS: OpenFlags =
    OpenFlags::SQLITE_OPEN_READ_ONLY.union(OpenFlags::SQLITE_OPEN_NOFOLLOW);
const WRITE_FLAGS: OpenFlags =
    OpenFlags::SQLITE_OPEN_READ_WRITE.union(OpenFlags::SQLITE_OPEN_NOFOLLOW);

/// Private installation store identity read from a database this build opens.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoreIdentity {
    pub application_id: i64,
    pub store_id: Uuid,
}

/// A data directory held under its exclusive lock while no store has it open.
pub struct StoppedStore {
    _data_dir: DataDir,
    /// The store in the data directory, or `None` when it has no database file.
    pub identity: Option<StoreIdentity>,
}

/// How much of an existing database an inspection requires.
#[derive(Clone, Copy)]
pub(super) enum Depth {
    /// The store this build opens: no owner or step it does not know, and a sound file.
    Supported,
    /// Only whose store it is. Another build may have made it, with steps this build does not
    /// know, and that build verifies its own store when it opens it.
    Identity,
}

/// Opens the data directory's writer and reader, with `companions` answering
/// `reviewq_companion_live()` and `reviewq_companion_gone()` on both.
pub(super) fn open_data_dir(
    path: &AbsolutePath,
    companions: &Arc<CompanionWatch>,
) -> Result<(DataDir, StoreIdentity, Connection, Connection), Error> {
    let schemas = schemas(Some(companions));
    let data_dir = DataDir::resolve(path)?;
    data_dir.try_lock()?;
    let identity = match data_dir.file("")? {
        Some(database) => {
            let identity = inspect_existing(&data_dir, database, Depth::Supported, &schemas)?;
            data_dir.reclaim_stages()?;
            identity
        }
        None => initialize(&data_dir, &schemas)?,
    };

    let mut writer = Connection::open_with_flags(data_dir.path(), WRITE_FLAGS)?;
    register(&writer, &schemas)?;
    configure(&writer, false)?;
    let mode = writer.query_row("PRAGMA journal_mode = WAL", [], |row| {
        row.get::<_, String>(0)
    })?;
    if mode != "wal" {
        return Err(Error::path(
            data_dir.path(),
            "could not enable SQLite WAL mode",
        ));
    }
    writer.pragma_update(None, "synchronous", "FULL")?;
    schema::run_pending(&mut writer, &schemas, data_dir.path())?;
    let reader = Connection::open_with_flags(data_dir.path(), READ_FLAGS)?;
    register(&reader, &schemas)?;
    configure(&reader, true)?;
    Ok((data_dir, identity, reader, writer))
}

pub(super) fn hold_stopped(path: &AbsolutePath) -> Result<Option<StoppedStore>, Error> {
    let data_dir = DataDir::resolve(path)?;
    if !data_dir.try_hold()? {
        return Ok(None);
    }
    let identity = match data_dir.file("")? {
        Some(database) => Some(inspect_existing(
            &data_dir,
            database,
            Depth::Supported,
            &schemas(None),
        )?),
        None => None,
    };
    Ok(Some(StoppedStore {
        _data_dir: data_dir,
        identity,
    }))
}

pub(super) fn probe(path: &AbsolutePath, depth: Depth) -> Result<StoreIdentity, Error> {
    let data_dir = DataDir::resolve(path)?;
    data_dir.try_lock()?;
    let database = data_dir
        .file("")?
        .ok_or_else(|| Error::path(data_dir.path(), "database file does not exist"))?;
    inspect_existing(&data_dir, database, depth, &schemas(None))
}

/// Every owner's steps after the store's own, in run order. With `companions`, the owners
/// carry their SQL functions; a connection that only inspects a file needs none.
fn schemas(companions: Option<&Arc<CompanionWatch>>) -> Vec<Schema> {
    let sqlite = Schema::new("sqlite", SQLITE_STEPS);
    let sqlite = match companions {
        Some(companions) => {
            let companions = Arc::clone(companions);
            sqlite.with_functions(Arc::new(move |connection| {
                crate::queue::stage::register(connection)?;
                watch::register(connection, &companions)
            }))
        }
        None => sqlite,
    };
    vec![sqlite]
}

/// Registers every owner's SQL functions on a connection that runs statements.
fn register(connection: &Connection, schemas: &[Schema]) -> Result<(), Error> {
    for functions in schemas
        .iter()
        .filter_map(|schema| schema.functions.as_ref())
    {
        functions(connection)?;
    }
    Ok(())
}

fn configure(connection: &Connection, read_only: bool) -> Result<(), Error> {
    connection.busy_timeout(BUSY_TIMEOUT)?;
    // SQLite creates WAL/SHM using the already-owner-only database mode.
    // Memory-backed temp storage keeps independent scratch files off disk.
    connection.execute_batch(
        "PRAGMA foreign_keys = ON; PRAGMA trusted_schema = OFF; PRAGMA temp_store = MEMORY;",
    )?;
    if read_only {
        connection.pragma_update(None, "query_only", true)?;
    }
    let enabled: bool = connection.pragma_query_value(None, "foreign_keys", |row| row.get(0))?;
    if !enabled {
        return Err(Error::Internal);
    }
    Ok(())
}

fn initialize(data_dir: &DataDir, schemas: &[Schema]) -> Result<StoreIdentity, Error> {
    for suffix in ["-wal", "-shm", "-journal"] {
        if data_dir.file(suffix)?.is_some() {
            return Err(Error::path(
                data_dir.path(),
                "SQLite sidecars already exist without a database",
            ));
        }
    }
    data_dir.reclaim_stages()?;
    let stage = data_dir.stage()?;
    let staged_file = create_private(&stage.database)?;
    let mut connection = Connection::open_with_flags(&stage.database, WRITE_FLAGS)?;
    configure(&connection, false)?;
    connection.pragma_update(None, "synchronous", "FULL")?;
    let identity = StoreIdentity {
        application_id: APPLICATION_ID,
        store_id: Uuid::new_v4(),
    };
    schema::create(&mut connection, schemas)?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.pragma_update(None, "application_id", APPLICATION_ID)?;
    tx.execute(
        "INSERT INTO store_meta(singleton, store_id) VALUES(1, ?1)",
        [identity.store_id.to_string()],
    )?;
    tx.commit()?;
    drop(connection);
    staged_file.sync_all()?;
    data_dir.publish(&stage.database)?;
    Ok(identity)
}

fn inspect_existing(
    data_dir: &DataDir,
    mut database: File,
    depth: Depth,
    schemas: &[Schema],
) -> Result<StoreIdentity, Error> {
    let original = data_dir.path();
    let mut wal = data_dir.file("-wal")?;
    let shm = data_dir.file("-shm")?;
    let journal = data_dir.file("-journal")?;
    let wal_is_retained = wal
        .as_ref()
        .map(File::metadata)
        .transpose()?
        .is_some_and(|meta| meta.len() > 0);
    let mut header = [0u8; 100];
    database.read_exact(&mut header).map_err(|error| {
        if error.kind() == io::ErrorKind::UnexpectedEof {
            Error::path(original, "empty or truncated SQLite file")
        } else {
            error.into()
        }
    })?;
    if &header[..16] != b"SQLite format 3\0" {
        return Err(Error::path(original, "not a SQLite database"));
    }
    if i32::from_be_bytes(header[68..72].try_into().expect("application ID field")) as i64
        != APPLICATION_ID
    {
        return Err(Error::path(
            original,
            "SQLite application ID belongs to a different format",
        ));
    }
    if journal.is_some() {
        return Err(Error::path(
            original,
            "unexpected SQLite rollback journal in the data directory",
        ));
    }
    if shm.is_some() && wal.is_none() {
        return Err(Error::path(
            original,
            "SQLite shared memory exists without its WAL",
        ));
    }

    let inspect = || -> Result<StoreIdentity, Error> {
        let base = Connection::open_with_flags(
            immutable_uri(original),
            READ_FLAGS | OpenFlags::SQLITE_OPEN_URI,
        )?;
        if !wal_is_retained {
            return verify(&base, original, depth, schemas);
        }
        let mut retained = wal.take().expect("retained WAL");
        wal::verify_header(&mut retained, &header, original)?;
        configure(&base, true)?;
        if matches!(depth, Depth::Supported) {
            schema::check(&base, schemas, original)?;
        }
        let base_id = read_store_id(&base, original)?;
        // An immutable SQLite handle skips committed WAL frames. A normal mode=ro
        // handle can create or modify the WAL index. Let SQLite recover the copy.
        let stage = data_dir.stage()?;
        database.rewind()?;
        copy_stable(database, &stage.database)?;
        copy_stable(retained, &stage.wal())?;
        let connection = Connection::open_with_flags(&stage.database, READ_FLAGS)?;
        let recovered = verify(&connection, original, depth, schemas)?;
        if recovered.store_id != base_id {
            return Err(Error::path(
                original,
                "SQLite WAL belongs to a different store identity",
            ));
        }
        Ok(recovered)
    };
    match inspect() {
        Err(Error::Sqlite(_)) => Err(Error::path(original, "SQLite verification failed")),
        result => result,
    }
}

fn immutable_uri(path: &Path) -> String {
    let mut uri = String::from("file:");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-_.~".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            write!(uri, "%{byte:02X}").expect("writing to String");
        }
    }
    uri.push_str("?mode=ro&immutable=1");
    uri
}

fn copy_stable(mut source: File, destination: &Path) -> Result<(), Error> {
    let mut output = create_private(destination)?;
    let before = source.metadata()?;
    let copied = io::copy(&mut source, &mut output)?;
    let after = source.metadata()?;
    if copied != before.len()
        || before.len() != after.len()
        || before.modified()? != after.modified()?
        || (before.ctime(), before.ctime_nsec()) != (after.ctime(), after.ctime_nsec())
    {
        return Err(Error::Busy);
    }
    Ok(())
}

fn verify(
    connection: &Connection,
    path: &Path,
    depth: Depth,
    schemas: &[Schema],
) -> Result<StoreIdentity, Error> {
    configure(connection, true)?;
    let application_id = connection.pragma_query_value(None, "application_id", |row| row.get(0))?;
    if application_id != APPLICATION_ID {
        return Err(Error::path(path, "unsupported SQLite application ID"));
    }
    if matches!(depth, Depth::Identity) {
        return Ok(StoreIdentity {
            application_id,
            store_id: read_store_id(connection, path)?,
        });
    }
    schema::check(connection, schemas, path)?;
    let result = connection.query_row("PRAGMA integrity_check(1)", [], |row| {
        row.get::<_, String>(0)
    })?;
    if result != "ok"
        || connection
            .query_row("PRAGMA foreign_key_check", [], |_| Ok(()))
            .optional()?
            .is_some()
    {
        return Err(Error::path(
            path,
            "SQLite integrity or foreign-key verification failed",
        ));
    }
    Ok(StoreIdentity {
        application_id,
        store_id: read_store_id(connection, path)?,
    })
}

fn read_store_id(connection: &Connection, path: &Path) -> Result<Uuid, Error> {
    let id = connection.query_row(
        "SELECT store_id FROM store_meta WHERE singleton = 1",
        [],
        |row| row.get::<_, String>(0),
    )?;
    Uuid::parse_str(&id).map_err(|_| Error::path(path, "invalid store identity"))
}
