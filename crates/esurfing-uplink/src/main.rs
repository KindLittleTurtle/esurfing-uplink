//! esurfing-uplink — the GZ University campus network client (Rust port).
//!
//! One process manages several uplinks. An instance is one adapter plus the
//! account that logs in through it; every adapter needs its own account.

mod cli;
mod manager;
mod support;
mod ui;
mod worker;

fn main() {
    cli::run();
}
