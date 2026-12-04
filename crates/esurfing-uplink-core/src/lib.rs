//! Core of the esurfing-uplink campus-network client: configuration, state, adapter
//! discovery, throughput sampling, the CDC portal protocol and its cipher table.
//!
//! Everything here is library code; `crates/esurfing-uplink` is the executable that
//! owns the command line, the per-instance workers and the control panel.

pub mod cfg;
pub mod clock;
pub mod error;
pub mod logfile;
pub mod netif;
pub mod netspeed;
pub mod portal;
pub mod secret;
pub mod singleinstance;
pub mod state;
pub mod web;
pub mod wintext;

pub use error::{io_english, open_error, Error, Result};

use std::sync::Arc;

/// Log sink handed to modules that need to report progress (the portal client
/// logs every algorithm assignment, for instance). `Arc` keeps it cheap to clone
/// into worker threads.
pub type Logger = Arc<dyn Fn(&str) + Send + Sync>;

/// A logger that discards everything.
pub fn noop_logger() -> Logger {
    Arc::new(|_| {})
}

/// Convenience: wrap a closure as a [`Logger`].
pub fn logger(f: impl Fn(&str) + Send + Sync + 'static) -> Logger {
    Arc::new(f)
}
