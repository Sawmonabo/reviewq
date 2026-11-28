//! SQLite initialization, non-mutating verification, and online backup.

use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, Read, Seek};
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use reviewq_app::access::AppError;
use reviewq_domain::session::AbsolutePath;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, backup};
use uuid::Uuid;

use super::profile::Profile;
use super::staging::{self, Stage};
use super::wal;
use crate::StoreError;
use crate::hosts::claude::watch::{self, CompanionWatch};

const SCHEMA: &str = concat!(
    include_str!("../schema.sql"),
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
);
pub(super) const APPLICATION_ID: i64 = 0x5256_5132;
pub(super) const FORMAT_ID: i64 = 2;
const BUSY_TIMEOUT: Duration = Duration::from_secs(2);
const BACKUP_DEADLINE: Duration = Duration::from_secs(30);
const READ_FLAGS: OpenFlags =
    OpenFlags::SQLITE_OPEN_READ_ONLY.union(OpenFlags::SQLITE_OPEN_NOFOLLOW);
const WRITE_FLAGS: OpenFlags =
    OpenFlags::SQLITE_OPEN_READ_WRITE.union(OpenFlags::SQLITE_OPEN_NOFOLLOW);

/// Private installation store identity obtained from the exact supported schema.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoreIdentity {
    pub application_id: i64,
    pub format: i64,
    pub store_id: Uuid,
}

/// Opens the profile's writer and reader, with `companions` answering
/// `reviewq_companion_live()` and `reviewq_companion_gone()` on both.
pub(super) fn open_profile(
    path: &AbsolutePath,
    companions: &Arc<CompanionWatch>,
) -> Result<(Profile, StoreIdentity, Connection, Connection), StoreError> {
    let profile = Profile::resolve(path)?;
    profile.try_lock()?;
    let identity = match profile.file("")? {
        Some(database) => {
            let identity = inspect_existing(&profile, database, Depth::Supported)?;
            staging::reclaim(&profile)?;
            identity
        }
        None => initialize(&profile)?,
    };

    let writer = Connection::open_with_flags(profile.path(), WRITE_FLAGS)?;
    configure(&writer, false)?;
    watch::register(&writer, companions)?;
    let mode = writer.query_row("PRAGMA journal_mode = WAL", [], |row| {
        row.get::<_, String>(0)
    })?;
    if mode != "wal" {
        return Err(StoreError::path(
            profile.path(),
            "could not enable SQLite WAL mode",
        ));
    }
    writer.pragma_update(None, "synchronous", "FULL")?;
    let reader = Connection::open_with_flags(profile.path(), READ_FLAGS)?;
    configure(&reader, true)?;
    watch::register(&reader, companions)?;
    Ok((profile, identity, reader, writer))
}

/// A profile held under its exclusive lock while no store has it open.
pub struct StoppedStore {
    _profile: Profile,
    /// The store in the profile, or `None` when it has no database file.
    pub identity: Option<StoreIdentity>,
}

pub(super) fn hold_stopped(path: &AbsolutePath) -> Result<Option<StoppedStore>, StoreError> {
    let profile = Profile::resolve(path)?;
    if !profile.try_hold()? {
        return Ok(None);
    }
    let identity = match profile.file("")? {
        Some(database) => Some(inspect_existing(&profile, database, Depth::Supported)?),
        None => None,
    };
    Ok(Some(StoppedStore {
        _profile: profile,
        identity,
    }))
}

/// How much of an existing profile an inspection requires.
#[derive(Clone, Copy)]
pub(super) enum Depth {
    /// The store this build opens: its format, its exact schema and a sound file.
    Supported,
    /// Only whose store it is. Another build may have made it, with a schema this build cannot
    /// check, and that build verifies its own store when it opens it.
    Identity,
}

pub(super) fn probe(path: &AbsolutePath, depth: Depth) -> Result<StoreIdentity, StoreError> {
    let profile = Profile::resolve(path)?;
    profile.try_lock()?;
    let database = profile
        .file("")?
        .ok_or_else(|| StoreError::path(profile.path(), "database file does not exist"))?;
    inspect_existing(&profile, database, depth)
}

fn configure(connection: &Connection, read_only: bool) -> Result<(), StoreError> {
    crate::queue::stage::register(connection)?;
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
        return Err(AppError::Internal.into());
    }
    Ok(())
}

fn initialize(profile: &Profile) -> Result<StoreIdentity, StoreError> {
    for suffix in ["-wal", "-shm", "-journal"] {
        if profile.file(suffix)?.is_some() {
            return Err(StoreError::path(
                profile.path(),
                "SQLite sidecars already exist without a database",
            ));
        }
    }
    staging::reclaim(profile)?;
    let stage = Stage::new(profile)?;
    let staged_file = staging::create_private(&stage.database)?;
    let mut connection = Connection::open_with_flags(&stage.database, WRITE_FLAGS)?;
    configure(&connection, false)?;
    connection.pragma_update(None, "synchronous", "FULL")?;
    let identity = StoreIdentity {
        application_id: APPLICATION_ID,
        format: FORMAT_ID,
        store_id: Uuid::new_v4(),
    };
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(SCHEMA)?;
    tx.pragma_update(None, "application_id", APPLICATION_ID)?;
    tx.pragma_update(None, "user_version", FORMAT_ID)?;
    tx.execute(
        "INSERT INTO service_state(singleton, store_id) VALUES(1, ?1)",
        [identity.store_id.to_string()],
    )?;
    tx.commit()?;
    drop(connection);
    staged_file.sync_all()?;
    profile.publish(&stage.database)?;
    Ok(identity)
}

fn inspect_existing(
    profile: &Profile,
    mut database: File,
    depth: Depth,
) -> Result<StoreIdentity, StoreError> {
    let original = profile.path();
    let mut wal = profile.file("-wal")?;
    let shm = profile.file("-shm")?;
    let journal = profile.file("-journal")?;
    let wal_is_retained = wal
        .as_ref()
        .map(File::metadata)
        .transpose()?
        .is_some_and(|meta| meta.len() > 0);
    let mut header = [0u8; 100];
    database.read_exact(&mut header).map_err(|error| {
        if error.kind() == io::ErrorKind::UnexpectedEof {
            StoreError::path(original, "empty or truncated SQLite file")
        } else {
            error.into()
        }
    })?;
    if &header[..16] != b"SQLite format 3\0" {
        return Err(StoreError::path(original, "not a SQLite database"));
    }
    if i32::from_be_bytes(header[68..72].try_into().expect("application ID field")) as i64
        != APPLICATION_ID
    {
        return Err(StoreError::path(
            original,
            "SQLite application ID belongs to a different format",
        ));
    }
    if journal.is_some() {
        return Err(StoreError::path(
            original,
            "unexpected SQLite rollback journal in the profile",
        ));
    }
    if shm.is_some() && wal.is_none() {
        return Err(StoreError::path(
            original,
            "SQLite shared memory exists without its WAL",
        ));
    }

    let inspect = || -> Result<StoreIdentity, StoreError> {
        let base = Connection::open_with_flags(
            immutable_uri(original),
            READ_FLAGS | OpenFlags::SQLITE_OPEN_URI,
        )?;
        if !wal_is_retained {
            return verify(&base, original, depth);
        }
        let mut retained = wal.take().expect("retained WAL");
        wal::verify_header(&mut retained, &header, original)?;
        configure(&base, true)?;
        let base_id = read_store_id(&base, original)?;
        // An immutable SQLite handle skips committed WAL frames. A normal mode=ro
        // handle can create or modify the WAL index. Let SQLite recover the copy.
        let stage = Stage::new(profile)?;
        database.rewind()?;
        copy_stable(database, &stage.database)?;
        copy_stable(retained, &stage.wal())?;
        let connection = Connection::open_with_flags(&stage.database, READ_FLAGS)?;
        let recovered = verify(&connection, original, depth)?;
        if recovered.store_id != base_id {
            return Err(StoreError::path(
                original,
                "SQLite WAL belongs to a different store identity",
            ));
        }
        Ok(recovered)
    };
    match inspect() {
        Err(error) if error.is_sqlite() => {
            Err(StoreError::path(original, "SQLite verification failed"))
        }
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

fn copy_stable(mut source: File, destination: &Path) -> Result<(), StoreError> {
    let mut output = staging::create_private(destination)?;
    let before = source.metadata()?;
    let copied = io::copy(&mut source, &mut output)?;
    let after = source.metadata()?;
    if copied != before.len()
        || before.len() != after.len()
        || before.modified()? != after.modified()?
        || (before.ctime(), before.ctime_nsec()) != (after.ctime(), after.ctime_nsec())
    {
        return Err(AppError::Busy.into());
    }
    Ok(())
}

type SchemaEntry = (String, String, String, Option<String>);

fn table_definitions(connection: &Connection) -> Result<Vec<SchemaEntry>, StoreError> {
    let mut statement = connection
        .prepare("SELECT type, name, tbl_name, sql FROM sqlite_schema ORDER BY type, name")?;
    let rows = statement.query_map([], |row| {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn verify(connection: &Connection, path: &Path, depth: Depth) -> Result<StoreIdentity, StoreError> {
    configure(connection, true)?;
    let application_id = connection.pragma_query_value(None, "application_id", |row| row.get(0))?;
    if application_id != APPLICATION_ID {
        return Err(StoreError::path(path, "unsupported SQLite application ID"));
    }
    let format = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if matches!(depth, Depth::Identity) {
        return Ok(StoreIdentity {
            application_id,
            format,
            store_id: read_store_id(connection, path)?,
        });
    }
    if format != FORMAT_ID {
        return Err(StoreError::path(path, "unsupported SQLite format version"));
    }
    let expected = Connection::open_in_memory()?;
    expected.execute_batch(SCHEMA)?;
    if table_definitions(connection)? != table_definitions(&expected)? {
        return Err(StoreError::other_build(path));
    }
    let result = connection.query_row("PRAGMA integrity_check(1)", [], |row| {
        row.get::<_, String>(0)
    })?;
    if result != "ok"
        || connection
            .query_row("PRAGMA foreign_key_check", [], |_| Ok(()))
            .optional()?
            .is_some()
    {
        return Err(StoreError::path(
            path,
            "SQLite integrity or foreign-key verification failed",
        ));
    }
    Ok(StoreIdentity {
        application_id,
        format,
        store_id: read_store_id(connection, path)?,
    })
}

fn read_store_id(connection: &Connection, path: &Path) -> Result<Uuid, StoreError> {
    let id = connection.query_row(
        "SELECT store_id FROM service_state WHERE singleton = 1",
        [],
        |row| row.get::<_, String>(0),
    )?;
    Uuid::parse_str(&id).map_err(|_| StoreError::path(path, "invalid store identity"))
}

pub(super) fn backup_database(
    source: &Connection,
    source_profile: &Profile,
    destination: &AbsolutePath,
) -> Result<StoreIdentity, StoreError> {
    let profile = Profile::resolve(destination)?;
    if !profile.shares_directory(source_profile)? {
        profile.try_lock()?;
    }
    for suffix in ["", "-wal", "-shm", "-journal"] {
        if profile.file(suffix)?.is_some() {
            return Err(StoreError::path(
                profile.path(),
                "backup destination is already occupied",
            ));
        }
    }
    staging::reclaim(&profile)?;
    let stage = Stage::new(&profile)?;
    let staged_file = staging::create_private(&stage.database)?;
    let mut target = Connection::open_with_flags(&stage.database, WRITE_FLAGS)?;
    configure(&target, false)?;
    target.pragma_update(None, "synchronous", "FULL")?;
    {
        let backup = backup::Backup::new(source, &mut target)?;
        let deadline = Instant::now() + BACKUP_DEADLINE;
        loop {
            if deadline <= Instant::now() {
                return Err(AppError::Busy.into());
            }
            match backup.step(128)? {
                backup::StepResult::Done => break,
                backup::StepResult::More => {}
                _ => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }
    target.pragma_update(None, "journal_mode", "DELETE")?;
    let identity = verify(&target, profile.path(), Depth::Supported)?;
    drop(target);
    staged_file.sync_all()?;
    profile.publish(&stage.database)?;
    Ok(identity)
}
