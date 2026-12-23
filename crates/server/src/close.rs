//! WebSocket close codes that only the server uses (docs/SPEC.md, section 5.4).
//! `collab_core::CloseCode` has the others.

pub const RESTARTING: u16 = 1012;
pub const SESSION_ENDED: u16 = 4401;
pub const NOT_ALLOWED: u16 = 4403;
pub const ROOM_DELETED: u16 = 4404;
pub const TOO_SLOW: u16 = 4408;
