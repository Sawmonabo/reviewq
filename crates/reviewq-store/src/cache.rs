//! A side database beside the main one that can always be rebuilt. A file this build cannot
//! use is replaced by a fresh one, at most once per `HEAL_INTERVAL`.

use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock, RwLockReadGuard};
use std::time::{Duration, Instant};

use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use uuid::Uuid;

use crate::Error;
use crate::files::{DataDir, create_private};
use crate::schema::{self, Schema};

/// What SQLite may leave beside the cache file.
const LEFTOVERS: [&str; 3] = ["-journal", "-wal", "-shm"];
const HEAL_INTERVAL: Duration = Duration::from_secs(10 * 60);
const WRITE_FLAGS: OpenFlags =
    OpenFlags::SQLITE_OPEN_READ_WRITE.union(OpenFlags::SQLITE_OPEN_NOFOLLOW);
/// The store whose cache this is, created with the file beside the record of steps.
const CACHE_META: &str = "CREATE TABLE cache_meta (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    store_id TEXT NOT NULL
) STRICT;
";

/// The one owner of discarding one side file. A file this build cannot use (one written for
/// other steps or another store, one SQLite cannot read, or WAL files ReviewQ never writes)
/// is replaced by a fresh file that has already passed the same check, so nothing is
/// discarded unless a usable file takes its place. The swap happens at most once per
/// `HEAL_INTERVAL`, so a file that keeps failing costs one rebuild per interval. Only the
/// side file's four names are ever touched, never the main database.
///
/// Every open connection holds the lock for reading, and a swap holds it for writing, so no
/// connection to the old file is left to write a journal beside the new one. The standard
/// lock on Linux prefers a waiting writer: a swap waits only for the connections already
/// open, and connections asked for meanwhile wait for the swap.
pub struct Cache {
    data_dir: Arc<DataDir>,
    store_id: Uuid,
    spec: CacheSpec,
    last_replaced: RwLock<Option<Instant>>,
}

impl Cache {
    pub(crate) fn new(data_dir: Arc<DataDir>, store_id: Uuid, spec: CacheSpec) -> Self {
        Self {
            data_dir,
            store_id,
            spec,
            last_replaced: RwLock::default(),
        }
    }

    /// Blocking: call from `spawn_blocking`. `None` when there is no file and `create` is
    /// false. `Unavailable` when the file cannot be used and may not be replaced yet.
    pub fn open(&self, create: bool) -> Result<Option<CacheConnection<'_>>, Error> {
        let held = self.read()?;
        match self.inspect()? {
            Some(Check::Usable(connection)) => {
                return Ok(Some(CacheConnection {
                    connection,
                    _held: held,
                }));
            }
            None if !create => return Ok(None),
            _ => {}
        }
        drop(held);
        self.replace(false)?;
        let held = self.read()?;
        match self.inspect()? {
            Some(Check::Usable(connection)) => Ok(Some(CacheConnection {
                connection,
                _held: held,
            })),
            _ => Err(Error::Unavailable),
        }
    }

    /// A read or write that finds the open file damaged discards it like a foreign file.
    pub fn after_failure(&self, error: &Error) {
        if let Error::Sqlite(error) = error
            && matches!(
                error.sqlite_error_code(),
                Some(rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase)
            )
        {
            let _ = self.replace(true);
        }
    }

    fn read(&self) -> Result<RwLockReadGuard<'_, Option<Instant>>, Error> {
        self.last_replaced.read().map_err(|_| Error::Internal)
    }

    /// `damaged` replaces a file that passed `inspect` but failed a later read or write. The
    /// caller must not hold a `CacheConnection`, which would wait on itself.
    fn replace(&self, damaged: bool) -> Result<(), Error> {
        let mut last = self.last_replaced.write().map_err(|_| Error::Internal)?;
        // Another caller may have created or replaced the file while this one waited.
        let found = match self.inspect()? {
            Some(Check::Usable(_)) if !damaged => return Ok(()),
            found => found.is_some(),
        };
        if found && last.is_some_and(|at| at.elapsed() < HEAL_INTERVAL) {
            return Err(Error::Unavailable);
        }
        let stage = self.data_dir.stage()?;
        self.create(&stage.database)?;
        let Check::Usable(staged) = self.verify(&stage.database)? else {
            return Err(Error::Unavailable);
        };
        drop(staged);
        if found {
            *last = Some(Instant::now());
            // A stale journal beside the fresh file would be rolled back into it.
            for leftover in LEFTOVERS {
                self.data_dir
                    .remove_sibling(&format!("{}{leftover}", self.spec.suffix))?;
            }
        }
        self.data_dir
            .replace_sibling(&stage.database, self.spec.suffix)?;
        Ok(())
    }

    /// `None` when there is no file and nothing left of one.
    fn inspect(&self) -> Result<Option<Check>, Error> {
        let suffix = self.spec.suffix;
        let exists = self.data_dir.file(suffix)?.is_some();
        let journal = self.data_dir.file(&format!("{suffix}-journal"))?.is_some();
        // A journal beside an existing file is SQLite's own crash recovery.
        if (!exists && journal)
            || self.data_dir.file(&format!("{suffix}-wal"))?.is_some()
            || self.data_dir.file(&format!("{suffix}-shm"))?.is_some()
        {
            return Ok(Some(Check::Unusable));
        }
        if !exists {
            return Ok(None);
        }
        self.verify(&self.path()).map(Some)
    }

    fn path(&self) -> PathBuf {
        let mut path = self.data_dir.path().as_os_str().to_os_string();
        path.push(self.spec.suffix);
        PathBuf::from(path)
    }

    fn create(&self, path: &Path) -> Result<(), Error> {
        let file = create_private(path)?;
        let mut connection = Connection::open_with_flags(path, WRITE_FLAGS)?;
        connection.pragma_update(None, "page_size", self.spec.page_bytes)?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(schema::RECORD)?;
        tx.execute_batch(CACHE_META)?;
        schema::run_missing(&tx, &[Schema::new(self.spec.suffix, self.spec.steps)])?;
        tx.pragma_update(None, "application_id", self.spec.application_id)?;
        tx.execute(
            "INSERT INTO cache_meta(singleton, store_id) VALUES(1, ?1)",
            [self.store_id.to_string()],
        )?;
        tx.commit()?;
        drop(connection);
        file.sync_all()?;
        Ok(())
    }

    /// Whether the file is exactly the one this build creates for this store. Busy, I/O and
    /// other failures are errors, so a passing moment never discards a good file.
    fn verify(&self, path: &Path) -> Result<Check, Error> {
        let connection = Connection::open_with_flags(path, WRITE_FLAGS)?;
        match self.matches_build(&connection) {
            Ok(true) => {}
            Ok(false) => return Ok(Check::Unusable),
            Err(error)
                if matches!(
                    error.sqlite_error_code(),
                    Some(rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase)
                ) =>
            {
                return Ok(Check::Unusable);
            }
            Err(error) => return Err(error.into()),
        }
        connection.pragma_update(None, "max_page_count", self.spec.max_pages)?;
        let page_limit =
            connection.pragma_query_value(None, "max_page_count", |row| row.get::<_, i64>(0))?;
        if page_limit != self.spec.max_pages {
            return Err(Error::Unavailable);
        }
        Ok(Check::Usable(connection))
    }

    /// The file's application ID, page size, journal mode, recorded steps (exactly steps 1 to
    /// n of the spec, under its suffix) and owning store all match.
    fn matches_build(&self, connection: &Connection) -> rusqlite::Result<bool> {
        connection.busy_timeout(Duration::from_millis(150))?;
        connection.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON;")?;
        let pragma =
            |name: &str| connection.pragma_query_value(None, name, |row| row.get::<_, i64>(0));
        let steps = (1..=self.spec.steps.len() as i64)
            .map(|step| (self.spec.suffix.to_owned(), step))
            .collect::<Vec<_>>();
        if pragma("application_id")? != self.spec.application_id
            || pragma("page_size")? != self.spec.page_bytes
            || connection.pragma_query_value(None, "journal_mode", |row| row.get::<_, String>(0))?
                != "delete"
            || schema::recorded(connection)? != Some(steps)
        {
            return Ok(false);
        }
        let owner = connection
            .query_row(
                "SELECT store_id FROM cache_meta WHERE singleton=1",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        Ok(owner == Some(self.store_id.to_string()))
    }
}

/// What one side file is: its name, its own application ID, its tables and its size limit.
#[derive(Clone, Copy)]
pub struct CacheSpec {
    /// The sibling file's name after the database's, and the owner its steps are recorded
    /// under.
    pub suffix: &'static str,
    pub application_id: i64,
    /// The owner's tables, one SQL text per step.
    pub steps: &'static [&'static str],
    pub page_bytes: i64,
    /// The most pages the file may hold. A pending DELETE journal is bounded by it too.
    pub max_pages: i64,
}

/// An open side-file connection, holding the cache's lock for reading until it closes.
pub struct CacheConnection<'a> {
    connection: Connection,
    _held: RwLockReadGuard<'a, Option<Instant>>,
}

impl Deref for CacheConnection<'_> {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        &self.connection
    }
}

impl DerefMut for CacheConnection<'_> {
    fn deref_mut(&mut self) -> &mut Connection {
        &mut self.connection
    }
}

enum Check {
    Usable(Connection),
    Unusable,
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::path::Path;

    use reviewq_utils::fs::AbsolutePath;
    use rusqlite::Connection;
    use uuid::Uuid;

    use super::{CACHE_META, Cache, CacheSpec, WRITE_FLAGS};
    use crate::files::{DataDir, create_private};
    use crate::schema::RECORD;

    const SPEC: CacheSpec = CacheSpec {
        suffix: ".test-cache",
        application_id: 0x5256_5443,
        steps: &["CREATE TABLE entries (id INTEGER PRIMARY KEY) STRICT;"],
        page_bytes: 4096,
        max_pages: 4096,
    };

    fn cache(database: &Path, store_id: Uuid) -> Cache {
        let data_dir =
            DataDir::resolve(&AbsolutePath::from_canonical(database.to_owned()).unwrap()).unwrap();
        Cache::new(data_dir.into(), store_id, SPEC)
    }

    /// A cache file for this store that records a step this build does not have, or one SQLite
    /// cannot read, is replaced by a working cache once; a second unusable file inside the
    /// interval is left alone; and a file this build made is kept as it is.
    #[test]
    fn an_unusable_cache_file_is_replaced_once_and_a_current_one_is_kept() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let database = temp.path().join("cache.sqlite3");
        let file = temp.path().join("cache.sqlite3.test-cache");
        let store_id = Uuid::new_v4();
        create_private(&file).unwrap();
        let old = Connection::open_with_flags(&file, WRITE_FLAGS).unwrap();
        old.execute_batch(&format!(
            "PRAGMA page_size=4096; {RECORD} {CACHE_META} {}
             INSERT INTO schema_steps(owner, step) VALUES('{suffix}', 1), ('{suffix}', 2);
             PRAGMA application_id={};
             INSERT INTO cache_meta(singleton, store_id) VALUES(1, '{store_id}');",
            SPEC.steps[0],
            SPEC.application_id,
            suffix = SPEC.suffix,
        ))
        .unwrap();
        drop(old);

        let first = cache(&database, store_id);
        let replaced = first.open(false).unwrap().unwrap();
        replaced
            .execute("INSERT INTO entries(id) VALUES (1)", [])
            .unwrap();
        let entries: i64 = replaced
            .query_row("SELECT count(*) FROM entries", [], |row| row.get(0))
            .unwrap();
        assert_eq!(entries, 1);
        drop(replaced);
        let inode = std::fs::metadata(&file).unwrap().ino();
        drop(cache(&database, store_id).open(false).unwrap().unwrap());
        assert_eq!(std::fs::metadata(&file).unwrap().ino(), inode);

        std::fs::write(&file, b"not a database ".repeat(400)).unwrap();
        assert!(first.open(true).is_err());
        assert!(cache(&database, store_id).open(true).unwrap().is_some());
    }
}
