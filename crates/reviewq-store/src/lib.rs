//! SQLite storage for an owner-only ReviewQ data directory: the database file and its two
//! workers, schema steps per owner, the change journal and its topics, replay receipts, side
//! databases that can always be rebuilt, and the transcript search index. It names no feature.

pub use cache::{Cache, CacheConnection, CacheSpec};
pub use database::{StoppedStore, Store, StoreIdentity, WriteTransaction};
pub use error::Error;
pub use files::DataDir;
pub use schema::{Schema, SqlFunctions};
pub use search_index::{IndexProof, IndexReader, IndexWriter, SearchIndex};

mod cache;
mod database;
mod error;
pub mod events;
mod files;
pub mod receipts;
mod schema;
mod search_index;
