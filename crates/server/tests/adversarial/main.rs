//! Attacks and failures beyond the specification tests. They use the same
//! harness and the same services.
#![cfg(target_os = "linux")]

#[path = "../../../collab-core/tests/spec/common.rs"]
#[allow(dead_code)]
mod common;
#[path = "../spec/harness/mod.rs"]
#[allow(dead_code, unused_imports)]
mod harness;

mod access;
mod connections;
mod failures;
