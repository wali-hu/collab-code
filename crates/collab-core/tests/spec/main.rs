//! Specification tests for `collab-core`.
//!
//! Each test is named after its rule in `docs/SPEC.md`. These tests define the
//! required behaviour: change the specification first, then the test.

mod common;
mod r01_convergence;
mod r02_positions;
mod r02_surrogate_pairs;
mod r07_undo;
mod r08_malformed_input;
mod r09_size_limits;
mod r11_cursors;
#[cfg(not(target_arch = "wasm32"))]
mod r36_processing_time;
