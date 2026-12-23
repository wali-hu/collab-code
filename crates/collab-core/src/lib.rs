//! Document sync engine and wire protocol.
//!
//! The browser (as WASM) and the server compile this same crate. It does no
//! I/O, starts no tasks and reads no clock of its own: callers pass bytes in
//! and get bytes back.
//!
//! The behaviour is specified by the numbered rules in `docs/SPEC.md`.

mod deleted;
mod engine;
mod limits;
mod mirror;
mod protocol;
mod waiting;
mod wire;

pub use engine::{
    ApplyError, EditError, LocalChange, ReceiveError, Received, SyncEngine, TextEdit,
    first_divergence, merge_updates,
};
pub use limits::Limits;
pub use protocol::{ClientMessage, CloseCode, Frame, FrameError, MessageError};
pub use yrs::sync::Clock;
