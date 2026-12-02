//! One bounded reader worker and one writer worker per private SQLite database.

use std::future::{Future, poll_fn};
use std::ops::Deref;
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use reviewq_utils::fs::AbsolutePath;
use reviewq_utils::{WaitError, wait};
use rusqlite::{Connection, Transaction, TransactionBehavior};
use tokio::sync::{mpsc, oneshot, watch};

use crate::cache::{Cache, CacheSpec};
use crate::events::{Subscribers, Subscription, Topic};
use crate::files::DataDir;
use crate::schema::Schema;
use crate::{Error, SearchIndex, events};

mod open;
mod wal;

pub use open::{StoppedStore, StoreIdentity};

const QUEUE_CAPACITY: usize = 64;

pub struct Store {
    /// A handle of its own on the data directory, so it never extends the workers' lock.
    folder: Arc<DataDir>,
    search_index: SearchIndex,
    identity: StoreIdentity,
    /// The longest a call waits for room in a worker queue.
    limit: Duration,
    workers: Mutex<Workers>,
    /// Set by `close`: a call still waiting for room in a worker queue leaves at once.
    closing: watch::Sender<bool>,
    /// The latest journal head, announced after each commit that recorded a journal row.
    events: watch::Sender<u64>,
    /// The jobs waiting for commits that touch their topics.
    subscribers: Arc<Subscribers>,
}

impl Store {
    /// How long `close` waits for accepted work to drain. A call still waiting for room leaves
    /// as `close` begins, so this covers the queued jobs and the writer's closing checkpoint,
    /// which syncs to disk.
    pub const CLOSE_DEADLINE: Duration = Duration::from_secs(10);

    /// Creates or verifies and opens a private database under its data directory's exclusive
    /// lock, with every owner's schema steps run and SQL functions registered on both workers.
    /// `Error::OtherBuild` when the file records an owner or step `schemas` does not have.
    /// `limit` is the longest a call waits for room in a worker queue.
    pub async fn open(
        path: AbsolutePath,
        schemas: Vec<Schema>,
        limit: Duration,
    ) -> Result<Self, Error> {
        tokio::task::spawn_blocking(move || {
            let (data_dir, identity, reader, writer) = open::open_data_dir(&path, &schemas)?;
            let head = events::head(&reader)?;
            let (events, _) = watch::channel(head);
            let folder = Arc::new(DataDir::resolve(&path)?);
            let data_dir = Arc::new(data_dir);
            let reader = Worker::start(reader, data_dir.clone(), false)?;
            let search_index = SearchIndex::new(&data_dir);
            let writer = Worker::start(writer, data_dir, true)?;
            Ok(Self {
                folder,
                search_index,
                identity,
                limit,
                workers: Mutex::new(Workers { reader, writer }),
                closing: watch::channel(false).0,
                events,
                subscribers: Arc::default(),
            })
        })
        .await
        .map_err(|_| Error::Internal)?
    }

    /// Takes the exclusive lock every open store holds on its data directory, which proves
    /// no process has the database open, and reads which store is there without changing it.
    /// Returns `None` when another process holds the lock. Keep the returned value alive for as
    /// long as the data directory must stay closed.
    pub fn hold_stopped(
        path: &AbsolutePath,
        schemas: &[Schema],
    ) -> Result<Option<StoppedStore>, Error> {
        open::hold_stopped(path, schemas)
    }

    /// Verifies a stopped existing database without mutating it or its sidecars: a sound file
    /// that records no owner or step `schemas` does not have.
    pub async fn probe(path: AbsolutePath, schemas: Vec<Schema>) -> Result<StoreIdentity, Error> {
        tokio::task::spawn_blocking(move || open::probe(&path, open::Depth::Supported, &schemas))
            .await
            .map_err(|_| Error::Internal)?
    }

    /// Reads whose store a stopped existing database holds, whatever build made it, without
    /// mutating it or its sidecars. For handing a data directory back to the build that made
    /// it, which verifies its own schema when it opens the store.
    pub async fn probe_identity(path: AbsolutePath) -> Result<StoreIdentity, Error> {
        tokio::task::spawn_blocking(move || open::probe(&path, open::Depth::Identity, &[]))
            .await
            .map_err(|_| Error::Internal)?
    }

    pub fn identity(&self) -> &StoreIdentity {
        &self.identity
    }

    /// The data directory that holds the database.
    pub fn folder(&self) -> &DataDir {
        &self.folder
    }

    /// The full-text index of agent transcripts, one per store.
    pub fn search_index(&self) -> &SearchIndex {
        &self.search_index
    }

    /// A side database beside this store's, owned by this store. Its repair memory lives in
    /// the returned value, so a caller keeps one for the life of the store.
    pub fn cache(&self, spec: CacheSpec) -> Cache {
        Cache::new(self.folder.clone(), self.identity.store_id, spec)
    }

    /// The latest journal head. Consumers recover missed events from the durable journal.
    pub fn watch_events(&self) -> watch::Receiver<u64> {
        self.events.subscribe()
    }

    /// Wakes after each commit that touched one of `topics` since the job last looked.
    pub fn subscribe(&self, topics: &[Topic]) -> Subscription {
        self.subscribers.subscribe(topics)
    }

    /// Refuses new work, sends away calls waiting for room, then drains accepted work and joins
    /// both workers to a deadline.
    pub async fn close(&self, timeout: Duration) -> Result<(), Error> {
        self.closing.send_replace(true);
        {
            let mut workers = self.workers.lock().map_err(|_| Error::Internal)?;
            workers.reader.sender.take();
            workers.writer.sender.take();
        }
        let deadline = Instant::now() + timeout;
        loop {
            let finished = {
                let mut workers = self.workers.lock().map_err(|_| Error::Internal)?;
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
                return Err(Error::Busy);
            }
            tokio::time::sleep(remaining.min(Duration::from_millis(5))).await;
        }
    }

    /// One read in a DEFERRED transaction on the reader thread.
    pub async fn read<T, E, F>(&self, f: F) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<Error> + Send + 'static,
        F: FnOnce(&Transaction<'_>) -> Result<T, E> + Send + 'static,
    {
        self.read_spending(&wait::Budget::new(self.limit), f).await
    }

    /// `read` for a call that waits more than once: its wait for room spends `budget`.
    pub async fn read_spending<T, E, F>(&self, budget: &wait::Budget, f: F) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<Error> + Send + 'static,
        F: FnOnce(&Transaction<'_>) -> Result<T, E> + Send + 'static,
    {
        self.submit_spending(false, budget, move |connection| {
            let tx = connection
                .transaction_with_behavior(TransactionBehavior::Deferred)
                .map_err(Error::from)?;
            let value = f(&tx)?;
            tx.commit().map_err(Error::from)?;
            Ok(value)
        })
        .await
    }

    /// One write in an IMMEDIATE transaction on the writer thread. After commit the store
    /// announces the journal head and wakes what the write changed.
    pub async fn write<T, E, F>(&self, f: F) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<Error> + Send + 'static,
        F: FnOnce(&mut WriteTransaction<'_>) -> Result<T, E> + Send + 'static,
    {
        self.write_prepared(|_| Ok(()), move |tx, ()| f(tx)).await
    }

    /// Prepares connection-local scratch before acquiring the persistent write lock.
    pub async fn write_prepared<T, P, E, S, F>(&self, prepare: S, f: F) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<Error> + Send + 'static,
        S: FnOnce(&mut Connection) -> Result<P, E> + Send + 'static,
        F: FnOnce(&mut WriteTransaction<'_>, P) -> Result<T, E> + Send + 'static,
    {
        let events = self.events.clone();
        let subscribers = self.subscribers.clone();
        self.submit(true, move |connection| {
            let prepared = prepare(connection)?;
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(Error::from)?;
            let mut tx = WriteTransaction {
                transaction,
                head: None,
                touched: Vec::new(),
            };
            let result = f(&mut tx, prepared)?;
            let WriteTransaction {
                transaction,
                head,
                touched,
            } = tx;
            transaction.commit().map_err(Error::from)?;
            if let Some(head) = head {
                events.send_replace(head);
            }
            subscribers.announce(&touched);
            Ok(result)
        })
        .await
    }

    async fn submit<T, E, F>(&self, write: bool, f: F) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<Error> + Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, E> + Send + 'static,
    {
        self.submit_spending(write, &wait::Budget::new(self.limit), f)
            .await
    }

    /// `submit` for a call that waits more than once: its wait for room spends `budget`.
    async fn submit_spending<T, E, F>(
        &self,
        write: bool,
        budget: &wait::Budget,
        f: F,
    ) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<Error> + Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, E> + Send + 'static,
    {
        let (response, receiver) = oneshot::channel();
        // The lock only hands out the worker's sender; waiting for room happens without it.
        // The channel serves waiters in arrival order, and a waiter that is dropped, as when its
        // caller's deadline passes, enqueues nothing. A waiter waits for room for at most what
        // is left of `budget`, and leaves with `Unavailable` once `close` begins, dropping its
        // copy of the sender so the worker can finish.
        let mut closing = self.closing.subscribe();
        let sender = {
            let workers = self.workers.lock().map_err(|_| Error::Internal)?;
            let worker = if write {
                &workers.writer
            } else {
                &workers.reader
            };
            worker.sender.clone().ok_or(Error::Unavailable)?
        };
        let job: Job = Box::new(move |connection| {
            if write || !response.is_closed() {
                let _ = response.send(f(connection));
            }
        });
        let (closing, waiting) = (&mut closing, &sender);
        let sent = budget
            .spend_async(move |deadline| async move {
                let mut closed = pin!(closing.wait_for(|closed| *closed));
                let mut send = pin!(wait::until(deadline, waiting.send(job)));
                poll_fn(|context| {
                    if closed.as_mut().poll(context).is_ready() {
                        return Poll::Ready(Err(WaitError::Closed));
                    }
                    send.as_mut().poll(context)
                })
                .await
            })
            .await;
        sent.map_err(Error::from)?.map_err(|_| Error::Unavailable)?;
        drop(sender);
        receiver
            .await
            .unwrap_or_else(|_| Err(Error::Unavailable.into()))
    }
}

/// The write handle. It derefs to the transaction, so queries are plain rusqlite calls, and it
/// carries what the store announces after commit.
pub struct WriteTransaction<'c> {
    transaction: Transaction<'c>,
    /// The journal head the write recorded, announced after commit.
    pub(crate) head: Option<u64>,
    /// The topics the write touched, announced after commit.
    touched: Vec<Topic>,
}

impl WriteTransaction<'_> {
    /// Wakes the jobs subscribed to `topic` once this write commits. Touching twice is the same
    /// as once, and a write that rolls back wakes nothing.
    pub fn touch(&mut self, topic: Topic) {
        if !self.touched.contains(&topic) {
            self.touched.push(topic);
        }
    }
}

impl<'c> Deref for WriteTransaction<'c> {
    type Target = Transaction<'c>;

    fn deref(&self) -> &Transaction<'c> {
        &self.transaction
    }
}

struct Workers {
    reader: Worker,
    writer: Worker,
}

struct Worker {
    sender: Option<mpsc::Sender<Job>>,
    join: Option<JoinHandle<()>>,
}

impl Worker {
    fn start(
        mut connection: Connection,
        data_dir: Arc<DataDir>,
        writer: bool,
    ) -> Result<Self, Error> {
        let (sender, mut receiver) = mpsc::channel::<Job>(QUEUE_CAPACITY);
        let name = if writer {
            "reviewq-sqlite-writer"
        } else {
            "reviewq-sqlite-reader"
        };
        // The thread holds the data directory, and so its lock, until its connection closes.
        let join = thread::Builder::new().name(name.into()).spawn(move || {
            while let Some(job) = receiver.blocking_recv() {
                job(&mut connection);
            }
            if writer {
                let _ = connection.execute_batch("PRAGMA wal_checkpoint(PASSIVE)");
            }
            drop(connection);
            drop(data_dir);
        })?;
        Ok(Self {
            sender: Some(sender),
            join: Some(join),
        })
    }

    fn finished(&self) -> bool {
        self.join.as_ref().is_none_or(JoinHandle::is_finished)
    }

    fn join(&mut self) -> Result<(), Error> {
        if let Some(join) = self.join.take() {
            join.join().map_err(|_| Error::Internal)?;
        }
        Ok(())
    }
}

type Job = Box<dyn FnOnce(&mut Connection) + Send>;

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    use reviewq_utils::fs::AbsolutePath;
    use tokio::sync::oneshot;
    use tokio::task::JoinHandle;

    use super::{Error, QUEUE_CAPACITY, Store};

    type Call = JoinHandle<Result<(), Error>>;

    /// Holds the writer until the returned sender is dropped, then fills its queue.
    async fn hold_and_fill(store: &Arc<Store>) -> (mpsc::Sender<()>, Call, Vec<Call>) {
        let (release, held) = mpsc::channel::<()>();
        let (started, running) = oneshot::channel();
        let holder = tokio::spawn({
            let store = store.clone();
            async move {
                store
                    .submit(true, move |_| {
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
                tokio::spawn(async move { store.submit(true, |_| Ok(())).await })
            })
            .collect();
        (release, holder, queued)
    }

    /// An installation that brings a previous release back asks only whose store it is, and
    /// the store may be one a build from before `store_meta` made, which kept its ID in
    /// `service_state`.
    #[test]
    fn the_identity_check_reads_a_store_made_before_store_meta() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = temp.path().join("older.sqlite3");
        let id = "0b0e6d2c-8f0a-4c56-9a57-3c1f0f3f8a11";
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(&format!(
            "PRAGMA application_id={};
             CREATE TABLE service_state (singleton INTEGER PRIMARY KEY, store_id TEXT NOT NULL);
             INSERT INTO service_state VALUES (1, '{id}');",
            0x5256_5132
        ))
        .unwrap();
        drop(db);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let identity = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(Store::probe_identity(
                AbsolutePath::from_canonical(path).unwrap(),
            ))
            .unwrap();
        assert_eq!(identity.store_id.to_string(), id);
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
                    Store::open(
                        AbsolutePath::from_canonical(path).unwrap(),
                        Vec::new(),
                        Duration::from_secs(55),
                    )
                    .await
                    .unwrap(),
                );

                let (release, holder, queued) = hold_and_fill(&store).await;
                tokio::time::sleep(Duration::from_millis(50)).await;
                let waiting = tokio::spawn({
                    let store = store.clone();
                    async move { store.submit(true, |_| Ok::<_, Error>(())).await }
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
                    async move { store.submit(true, |_| Ok::<_, Error>(())).await }
                });
                tokio::time::sleep(Duration::from_millis(50)).await;
                let closing = tokio::spawn({
                    let store = store.clone();
                    async move { store.close(Store::CLOSE_DEADLINE).await }
                });
                // The writer is still held, so the waiter can only leave because `close` began.
                let left = tokio::time::timeout(Store::CLOSE_DEADLINE, waiting)
                    .await
                    .unwrap()
                    .unwrap();
                assert!(matches!(left, Err(Error::Unavailable)));
                drop(release);
                closing.await.unwrap().unwrap();
                holder.await.unwrap().unwrap();
                for call in queued {
                    call.await.unwrap().unwrap();
                }
            });
    }
}
