//! Runs the real server program and talks to it from outside.
//!
//! Needs the services from `compose.test.yml`.

mod relay;
mod server;
mod socket;
mod user;

use std::time::{Duration, Instant};

pub use server::{Server, World};
pub use socket::{Client, Socket, converge};
pub use user::User;

pub const SECOND: Duration = Duration::from_secs(1);

/// Waits until `done` returns true. Panics with `what` if that takes too long.
pub async fn within(limit: Duration, what: &str, mut done: impl AsyncFnMut() -> bool) -> Duration {
    let start = Instant::now();
    while !done().await {
        assert!(start.elapsed() < limit, "not within {limit:?}: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    start.elapsed()
}

/// Address of a test service, which CI can change.
fn service(variable: &str, default: &str) -> String {
    std::env::var(variable).unwrap_or_else(|_| default.to_owned())
}
