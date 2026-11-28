//! One bounded reader worker and one writer worker per private SQLite profile.

use std::future::{Future, poll_fn};
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use reviewq_app::access::AppError;
use reviewq_app::wait;
use reviewq_domain::identity::EventCursor;
use reviewq_domain::session::AbsolutePath;
use rusqlite::{Connection, Transaction, TransactionBehavior};
use tokio::sync::{mpsc, oneshot, watch};

use crate::StoreError;
use crate::hosts::claude::watch::CompanionWatch;

mod database;
mod display_cache;
mod profile;
mod search_index;
mod staging;
mod wal;

pub use database::{StoppedStore, StoreIdentity};

const QUEUE_CAPACITY: usize = 64;

type Job = Box<dyn FnOnce(&mut Connection, &Arc<profile::Profile>) + Send>;

struct Worker {
    sender: Option<mpsc::Sender<Job>>,
    join: Option<JoinHandle<()>>,
}

struct Workers {
    reader: Worker,
    writer: Worker,
}

pub struct SqliteStore {
    pub(crate) companions: Arc<CompanionWatch>,
    display_builds: Arc<display_cache::Builds>,
    search_indexes: Arc<search_index::Indexes>,
    identity: StoreIdentity,
    workers: Mutex<Workers>,
    /// Set by `close`: a call still waiting for room in a worker queue leaves at once.
    closing: watch::Sender<bool>,
    wakeup: watch::Sender<EventCursor>,
    delivery_wakeup: watch::Sender<()>,
    desktop_wakeup: watch::Sender<()>,
    projection_wakeup: watch::Sender<()>,
}

pub(crate) struct WriteTx<'connection> {
    pub(crate) sql: Transaction<'connection>,
    pub(crate) wakeup: Option<EventCursor>,
    pub(crate) delivery_changed: bool,
    pub(crate) desktop_changed: bool,
    pub(crate) projection_changed: bool,
}

impl SqliteStore {
    /// How long `close` waits for accepted work to drain. A call still waiting for room leaves
    /// as `close` begins, so this covers the queued jobs and the writer's closing checkpoint,
    /// which syncs to disk.
    pub const CLOSE_DEADLINE: Duration = Duration::from_secs(10);

    /// Creates or verifies and opens a private profile under its exclusive lock.
    pub async fn open(path: AbsolutePath) -> Result<Self, StoreError> {
        tokio::task::spawn_blocking(move || {
            let companions = Arc::new(CompanionWatch::start());
            let (profile, identity, reader, writer) = database::open_profile(&path, &companions)?;
            let head = read_head(&reader)?;
            let (wakeup, _) = watch::channel(head);
            let (delivery_wakeup, _) = watch::channel(());
            let (desktop_wakeup, _) = watch::channel(());
            let (projection_wakeup, _) = watch::channel(());
            let profile = Arc::new(profile);
            let reader = Worker::start(reader, profile.clone(), false)?;
            let search_indexes = Arc::new(search_index::Indexes::new(&profile));
            let writer = Worker::start(writer, profile, true)?;
            Ok(Self {
                companions,
                display_builds: Arc::new(display_cache::Builds::default()),
                search_indexes,
                identity,
                workers: Mutex::new(Workers { reader, writer }),
                closing: watch::channel(false).0,
                wakeup,
                delivery_wakeup,
                desktop_wakeup,
                projection_wakeup,
            })
        })
        .await
        .map_err(|_| AppError::Internal)?
    }

    /// Takes the exclusive lock every open store holds on its profile directory, which proves
    /// no process has the database open, and reads which store is there without changing it.
    /// Returns `None` when another process holds the lock. Keep the returned value alive for as
    /// long as the profile must stay closed.
    pub fn hold_stopped(path: &AbsolutePath) -> Result<Option<StoppedStore>, StoreError> {
        database::hold_stopped(path)
    }

    /// Verifies a stopped existing profile without mutating the database or its sidecars.
    pub async fn probe(path: AbsolutePath) -> Result<StoreIdentity, StoreError> {
        tokio::task::spawn_blocking(move || database::probe(&path, database::Depth::Supported))
            .await
            .map_err(|_| AppError::Internal)?
    }

    /// Reads whose store a stopped existing profile holds, whatever build made it, without
    /// mutating the database or its sidecars. For handing a profile back to the build that
    /// made it, which verifies its own schema when it opens the store.
    pub async fn probe_identity(path: AbsolutePath) -> Result<StoreIdentity, StoreError> {
        tokio::task::spawn_blocking(move || database::probe(&path, database::Depth::Identity))
            .await
            .map_err(|_| AppError::Internal)?
    }

    pub fn identity(&self) -> &StoreIdentity {
        &self.identity
    }

    pub fn history_search_index(
        &self,
    ) -> Arc<dyn reviewq_app::history::search::index::SearchIndex> {
        self.search_indexes.clone()
    }

    /// Latest commit hint. Consumers recover missed events from the durable journal.
    pub fn subscribe(&self) -> watch::Receiver<EventCursor> {
        self.wakeup.subscribe()
    }

    /// Wake the delivery dispatcher only after a committed outbox change.
    pub fn subscribe_deliveries(&self) -> watch::Receiver<()> {
        self.delivery_wakeup.subscribe()
    }

    pub fn subscribe_desktop(&self) -> watch::Receiver<()> {
        self.desktop_wakeup.subscribe()
    }

    pub fn subscribe_checkout_projections(&self) -> watch::Receiver<()> {
        self.projection_wakeup.subscribe()
    }

    /// Creates a verified recovery copy at a new private destination.
    pub async fn backup(&self, path: AbsolutePath) -> Result<StoreIdentity, StoreError> {
        self.submit(false, move |connection, source_profile| {
            database::backup_database(connection, source_profile, &path)
        })
        .await
    }

    /// Refuses new work, sends away calls waiting for room, then drains accepted work and joins
    /// both workers to a deadline.
    pub async fn close(&self, timeout: Duration) -> Result<(), StoreError> {
        self.closing.send_replace(true);
        {
            let mut workers = self.workers.lock().map_err(|_| AppError::Internal)?;
            workers.reader.sender.take();
            workers.writer.sender.take();
        }
        let deadline = Instant::now() + timeout;
        loop {
            let finished = {
                let mut workers = self.workers.lock().map_err(|_| AppError::Internal)?;
                let done = workers.reader.finished() && workers.writer.finished();
                if done {
                    workers.reader.join()?;
                    workers.writer.join()?;
                }
                done
            };
            if finished {
                return Ok(());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(AppError::Busy.into());
            }
            tokio::time::sleep(remaining.min(Duration::from_millis(5))).await;
        }
    }

    pub(crate) async fn read<T, F>(&self, f: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&Transaction<'_>) -> Result<T, StoreError> + Send + 'static,
    {
        self.read_spending(&wait::Budget::default(), f).await
    }

    /// `read` for a call that waits more than once: its wait for room spends `budget`.
    async fn read_spending<T, F>(&self, budget: &wait::Budget, f: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&Transaction<'_>) -> Result<T, StoreError> + Send + 'static,
    {
        self.submit_spending(false, budget, move |connection, _| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Deferred)?;
            let value = f(&tx)?;
            tx.commit()?;
            Ok(value)
        })
        .await
    }

    pub(crate) async fn write<T, F>(&self, f: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&mut WriteTx<'_>) -> Result<T, StoreError> + Send + 'static,
    {
        self.write_prepared(|_| Ok(()), move |tx, ()| f(tx)).await
    }

    /// Prepares connection-local scratch before acquiring the persistent write lock.
    pub(crate) async fn write_prepared<T, P, S, F>(&self, prepare: S, f: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        S: FnOnce(&mut Connection) -> Result<P, StoreError> + Send + 'static,
        F: FnOnce(&mut WriteTx<'_>, P) -> Result<T, StoreError> + Send + 'static,
    {
        let wakeup = self.wakeup.clone();
        let delivery_wakeup = self.delivery_wakeup.clone();
        let desktop_wakeup = self.desktop_wakeup.clone();
        let projection_wakeup = self.projection_wakeup.clone();
        self.submit(true, move |connection, _| {
            let prepared = prepare(connection)?;
            let sql = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut tx = WriteTx {
                sql,
                wakeup: None,
                delivery_changed: false,
                desktop_changed: false,
                projection_changed: false,
            };
            let result = f(&mut tx, prepared)?;
            tx.sql.commit()?;
            if let Some(cursor) = tx.wakeup {
                wakeup.send_replace(cursor);
            }
            if tx.delivery_changed {
                delivery_wakeup.send_replace(());
            }
            if tx.desktop_changed {
                desktop_wakeup.send_replace(());
            }
            if tx.projection_changed {
                projection_wakeup.send_replace(());
            }
            Ok(result)
        })
        .await
    }

    async fn submit<T, F>(&self, write: bool, f: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection, &Arc<profile::Profile>) -> Result<T, StoreError>
            + Send
            + 'static,
    {
        self.submit_spending(write, &wait::Budget::default(), f)
            .await
    }

    /// `submit` for a call that waits more than once: its wait for room spends `budget`.
    async fn submit_spending<T, F>(
        &self,
        write: bool,
        budget: &wait::Budget,
        f: F,
    ) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection, &Arc<profile::Profile>) -> Result<T, StoreError>
            + Send
            + 'static,
    {
        let (response, receiver) = oneshot::channel();
        // The lock only hands out the worker's sender; waiting for room happens without it.
        // The channel serves waiters in arrival order, and a waiter that is dropped, as when its
        // caller's deadline passes, enqueues nothing. A waiter waits for room for at most what
        // is left of `budget`, and leaves with `Unavailable` once `close` begins, dropping its
        // copy of the sender so the worker can finish.
        let mut closing = self.closing.subscribe();
        let sender = {
            let workers = self.workers.lock().map_err(|_| AppError::Internal)?;
            let worker = if write {
                &workers.writer
            } else {
                &workers.reader
            };
            worker.sender.clone().ok_or(AppError::Unavailable)?
        };
        let job: Job = Box::new(move |connection, profile| {
            if write || !response.is_closed() {
                let _ = response.send(f(connection, profile));
            }
        });
        let (closing, waiting) = (&mut closing, &sender);
        let sent = budget
            .spend_async(move |deadline| async move {
                let mut closed = pin!(closing.wait_for(|closed| *closed));
                let mut send = pin!(wait::until(deadline, waiting.send(job)));
                poll_fn(|context| {
                    if closed.as_mut().poll(context).is_ready() {
                        return Poll::Ready(Err(AppError::Unavailable));
                    }
                    send.as_mut().poll(context)
                })
                .await
            })
            .await;
        sent?.map_err(|_| AppError::Unavailable)?;
        drop(sender);
        receiver.await.map_err(|_| AppError::Unavailable)?
    }
}

impl Worker {
    fn start(
        mut connection: Connection,
        profile: Arc<profile::Profile>,
        writer: bool,
    ) -> Result<Self, StoreError> {
        let (sender, mut receiver) = mpsc::channel::<Job>(QUEUE_CAPACITY);
        let name = if writer {
            "reviewq-sqlite-writer"
        } else {
            "reviewq-sqlite-reader"
        };
        let join = thread::Builder::new().name(name.into()).spawn(move || {
            while let Some(job) = receiver.blocking_recv() {
                job(&mut connection, &profile);
            }
            if writer {
                let _ = connection.execute_batch("PRAGMA wal_checkpoint(PASSIVE)");
            }
            drop(connection);
            drop(profile);
        })?;
        Ok(Self {
            sender: Some(sender),
            join: Some(join),
        })
    }

    fn finished(&self) -> bool {
        self.join.as_ref().is_none_or(JoinHandle::is_finished)
    }

    fn join(&mut self) -> Result<(), StoreError> {
        if let Some(join) = self.join.take() {
            join.join().map_err(|_| AppError::Internal)?;
        }
        Ok(())
    }
}

pub(crate) fn read_head(connection: &Connection) -> Result<EventCursor, StoreError> {
    let value = connection.query_row(
        "SELECT event_head FROM service_state WHERE singleton=1",
        [],
        |row| row.get::<_, i64>(0),
    )?;
    EventCursor::try_from(value).map_err(|_| AppError::Internal.into())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    use reviewq_app::access::AppError;
    use reviewq_domain::session::AbsolutePath;
    use tokio::sync::oneshot;
    use tokio::task::JoinHandle;

    use super::{QUEUE_CAPACITY, SqliteStore, StoreError};

    type Call = JoinHandle<Result<(), StoreError>>;

    /// Holds the writer until the returned sender is dropped, then fills its queue.
    async fn hold_and_fill(store: &Arc<SqliteStore>) -> (mpsc::Sender<()>, Call, Vec<Call>) {
        let (release, held) = mpsc::channel::<()>();
        let (started, running) = oneshot::channel();
        let holder = tokio::spawn({
            let store = store.clone();
            async move {
                store
                    .submit(true, move |_, _| {
                        let _ = started.send(());
                        let _ = held.recv();
                        Ok(())
                    })
                    .await
            }
        });
        running.await.unwrap();
        let queued = (0..QUEUE_CAPACITY)
            .map(|_| {
                let store = store.clone();
                tokio::spawn(async move { store.submit(true, |_, _| Ok(())).await })
            })
            .collect();
        (release, holder, queued)
    }

    /// A write that finds the writer's queue full waits for room and completes, instead of
    /// being refused as busy. Once `close` begins, a write still waiting for room leaves at
    /// once as unavailable, and `close` still drains every write the queue accepted.
    #[test]
    fn a_full_queue_makes_a_call_wait_until_close() {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(async {
                let temp = tempfile::tempdir().unwrap();
                std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700))
                    .unwrap();
                let path = temp.path().join("queue.sqlite3");
                let store = Arc::new(
                    SqliteStore::open(AbsolutePath::from_canonical(path).unwrap())
                        .await
                        .unwrap(),
                );

                let (release, holder, queued) = hold_and_fill(&store).await;
                tokio::time::sleep(Duration::from_millis(50)).await;
                let waiting = tokio::spawn({
                    let store = store.clone();
                    async move { store.submit(true, |_, _| Ok(())).await }
                });
                tokio::time::sleep(Duration::from_millis(50)).await;
                assert!(!waiting.is_finished());
                drop(release);
                waiting.await.unwrap().unwrap();
                holder.await.unwrap().unwrap();
                for call in queued {
                    call.await.unwrap().unwrap();
                }

                let (release, holder, queued) = hold_and_fill(&store).await;
                tokio::time::sleep(Duration::from_millis(50)).await;
                let waiting = tokio::spawn({
                    let store = store.clone();
                    async move { store.submit(true, |_, _| Ok(())).await }
                });
                tokio::time::sleep(Duration::from_millis(50)).await;
                let closing = tokio::spawn({
                    let store = store.clone();
                    async move { store.close(SqliteStore::CLOSE_DEADLINE).await }
                });
                // The writer is still held, so the waiter can only leave because `close` began.
                let left = tokio::time::timeout(SqliteStore::CLOSE_DEADLINE, waiting)
                    .await
                    .unwrap()
                    .unwrap();
                assert!(matches!(
                    left.map_err(StoreError::app),
                    Err(AppError::Unavailable)
                ));
                drop(release);
                closing.await.unwrap().unwrap();
                holder.await.unwrap().unwrap();
                for call in queued {
                    call.await.unwrap().unwrap();
                }
            });
    }
}
