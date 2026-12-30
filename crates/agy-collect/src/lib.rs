pub mod conv_db;
pub mod discovery;
pub mod indexer;
pub mod sqlite_ro;
pub mod summaries;
pub mod transcript;

pub use discovery::{DiscoveredRoot, discover_default_roots, discover_roots};
pub use indexer::{Collector, SyncReport};
pub use sqlite_ro::open_readonly_sqlite;
