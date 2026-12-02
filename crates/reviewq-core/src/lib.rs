//! Shared ReviewQ use-case contracts for service adapters, and `Core`, the one value that opens
//! the store with every feature's tables and holds the features' memory between calls.

use std::sync::Arc;

use reviewq_protocol::tools::deadlines::LONG;
use reviewq_store::events::{Subscription, Topic};
use reviewq_store::{Schema, StoppedStore, Store, StoreIdentity};
use reviewq_utils::fs::AbsolutePath;

pub use error::{Error, Result};
pub use sqlite::WATCH_TICK;

use crate::sqlite::connection::{Builds, DISPLAY_CACHE};
use crate::sqlite::hosts::claude::watch::{self, CompanionWatch};

pub mod access;
pub mod actions;
pub mod actor;
pub mod changes;
mod cursor;
pub mod decisions;
pub mod error;
pub mod events;
pub mod followups;
pub mod git_hosting;
pub mod history;
pub mod hosts;
pub mod launch;
pub mod ledger;
pub mod markdown;
pub mod notifications;
pub mod providers;
pub mod queue;
mod receipts;
pub mod reports;
pub mod retry;
mod rows;
pub mod search;
pub mod settings;
pub mod sources;
mod sqlite;
pub mod system;
pub mod workflow;
pub mod workspace;

/// The one step of the owner `sqlite`: the tables of every feature without an owner of its
/// own, in today's order, and the feature counters' one row. The store runs its own tables
/// before it.
const SQLITE_STEPS: &[&str] = &[concat!(
    include_str!("sqlite/schema/reviews.sql"),
    "\n",
    include_str!("sqlite/schema/reports.sql"),
    "\n",
    include_str!("sqlite/schema/notifications.sql"),
    "\n\n",
    include_str!("sqlite/schema/decisions.sql"),
    "\n",
    include_str!("sqlite/schema/actions.sql"),
    "\n",
    include_str!("sqlite/schema/followups.sql"),
    "\n",
    include_str!("sqlite/schema/workflow_receipts.sql"),
    "\n",
    include_str!("sqlite/schema/recovery.sql"),
    "\n",
    include_str!("sqlite/schema/history_index.sql"),
    "\n",
    include_str!("sqlite/schema/sources.sql"),
    include_str!("sqlite/schema/source_history.sql"),
    "\n",
    include_str!("sqlite/schema/launches.sql"),
    "\n",
    include_str!("sqlite/schema/claude.sql"),
    "\n",
    include_str!("sqlite/schema/ledger.sql"),
    "\n",
    include_str!("sqlite/schema/projection_evidence.sql"),
    "\n",
    include_str!("sqlite/schema/queue.sql"),
    "\n",
    include_str!("sqlite/schema/questions.sql"),
    "\nINSERT INTO service_state(singleton) VALUES (1);\n",
)];

/// The running core. Cheap to clone; every clone is the same core.
#[derive(Clone)]
pub struct Core(Arc<Inner>);

impl Core {
    /// Builds the features' memory, opens the store with every owner's schema and SQL
    /// functions, and waits at most `LONG` for room in its queues. The store's own error is
    /// returned unchanged, because `reviewq serve` prints it.
    pub async fn open(options: Options) -> Result<Self, reviewq_store::Error> {
        let companions = Arc::new(CompanionWatch::start());
        let store = Store::open(options.database, schemas(Some(&companions)), LONG).await?;
        let display_builds = Arc::new(Builds::new(store.cache(DISPLAY_CACHE)));
        Ok(Self(Arc::new(Inner {
            store,
            cursor_key: options.cursor_key,
            companions,
            display_builds,
            markdown: markdown::State::new(),
        })))
    }

    /// Whether a stopped database opens with this build, without building any feature's
    /// memory. The store's own error, so the installer can tell another build's data apart.
    pub async fn probe(database: AbsolutePath) -> Result<StoreIdentity, reviewq_store::Error> {
        Store::probe(database, schemas(None)).await
    }

    /// The uninstaller's hold on a stopped data directory, checked against the same owners and
    /// steps as `probe`.
    pub fn hold_stopped(
        database: &AbsolutePath,
    ) -> Result<Option<StoppedStore>, reviewq_store::Error> {
        Store::hold_stopped(database, &schemas(None))
    }

    pub fn store(&self) -> &Store {
        &self.0.store
    }

    pub fn markdown(&self) -> markdown::Markdown<'_> {
        markdown::Markdown { core: self }
    }

    /// Wakes after each commit that touched one of `topics`, such as `hosts::DELIVERY`.
    pub fn subscribe(&self, topics: &[Topic]) -> Subscription {
        self.0.store.subscribe(topics)
    }

    /// Refuses new work, drains what the store accepted and joins its workers.
    pub async fn close(&self) -> Result<(), Error> {
        Ok(self.0.store.close(Store::CLOSE_DEADLINE).await?)
    }
}

/// The store and the memory features keep between calls.
struct Inner {
    store: Store,
    /// Seals page cursors.
    cursor_key: [u8; 32],
    /// The Claude companion watch behind `reviewq_companion_live` and `reviewq_companion_gone`.
    companions: Arc<CompanionWatch>,
    /// The report display index's build slots and its one side database.
    display_builds: Arc<Builds>,
    /// The prepared tables and the indexed long table.
    markdown: markdown::State,
}

/// What the program passes in: what is not in the database.
pub struct Options {
    pub database: AbsolutePath,
    /// Random per process, so a page cursor never outlives a restart.
    pub cursor_key: [u8; 32],
}

/// Every owner's schema after the store's own, in run order. With `companions`, the owners
/// carry their SQL functions; a connection that only inspects a file needs none. `settings`
/// runs before `sqlite`: no index or trigger of either is made on the other's tables.
fn schemas(companions: Option<&Arc<CompanionWatch>>) -> Vec<Schema> {
    let sqlite = Schema::new("sqlite", SQLITE_STEPS);
    let sqlite = match companions {
        Some(companions) => {
            let companions = Arc::clone(companions);
            sqlite.with_functions(Arc::new(move |connection| {
                sqlite::queue::stage::register(connection)?;
                watch::register(connection, &companions)
            }))
        }
        None => sqlite,
    };
    vec![settings::SCHEMA, sqlite]
}
