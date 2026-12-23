//! Specification tests for the server program.
//!
//! Each test is named after its rule in `docs/SPEC.md`. These tests define the
//! required behaviour: change the specification first, then the test.
//!
//! They need Postgres, Redis and the OAuth server:
//! `docker compose -f compose.test.yml up -d --wait`
#![cfg(target_os = "linux")]

#[path = "../../../collab-core/tests/spec/common.rs"]
#[allow(dead_code)]
mod common;
mod harness;

mod r01_convergence;
mod r03_roles;
mod r04_durability;
mod r05_offline;
mod r06_instances;
mod r08_malformed_input;
mod r09_limits;
mod r10_compaction;
mod r11_presence;
mod r13_links;
mod r15_owner_actions;
mod r16_login;
mod r17_sessions;
mod r28_slow_clients;
mod r29_shutdown;
mod r30_health;
mod r34_secrets;
mod r36_processing_time;
mod r38_authors;
