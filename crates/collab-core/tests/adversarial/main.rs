//! Attacks on `collab-core` that go beyond the specification tests.
//!
//! `wire` builds updates byte by byte, because a modified client is not limited
//! to what this crate would send.

#[path = "../spec/common.rs"]
#[allow(dead_code)]
mod common;
mod hostile_updates;
mod limits;
mod review_findings;
mod second_review;
mod server_support;
mod sessions;
mod wire;
