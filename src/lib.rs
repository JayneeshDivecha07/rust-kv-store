//! A log-structured key-value store with crash recovery and compaction.
//!
//! ```no_run
//! let store = kvs::KvStore::open("data")?;
//! store.set(b"language", b"Rust")?;
//! assert_eq!(store.get(b"language")?, Some(b"Rust".to_vec()));
//! # Ok::<(), kvs::Error>(())
//! ```

pub mod crc32;
mod error;
pub mod protocol;
mod record;
mod store;

pub use error::{Error, Result};
pub use store::{KvStore, Options, RecoveryReport, SyncPolicy};
