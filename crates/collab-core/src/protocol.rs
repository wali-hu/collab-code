#![expect(unused_variables, reason = "not implemented yet")]

use serde::Deserialize;

/// WebSocket close codes this crate can ask for (docs/SPEC.md, section 5.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum CloseCode {
    FrameTooLarge = 1009,
    Malformed = 4400,
    DocumentTooLarge = 4409,
}

/// A binary WebSocket frame (docs/SPEC.md, section 5.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    /// `0x01`: "this is what I have".
    SyncRequest { state_vector: Vec<u8> },
    /// `0x02`: the updates the other side is missing.
    SyncReply { seq: u32, update: Vec<u8> },
    /// `0x03`: a live update.
    Update { seq: u32, update: Vec<u8> },
    /// `0x04`: everything up to `seq` is saved.
    Ack { seq: u32 },
}

impl Frame {
    pub fn encode(&self) -> Vec<u8> {
        todo!("encode frame")
    }

    /// Splits a frame into its parts. Payloads are not checked here.
    pub fn decode(bytes: &[u8], max_bytes: usize) -> Result<Self, FrameError> {
        todo!("decode frame")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FrameError {
    #[error("frame is empty")]
    Empty,
    #[error("unknown frame type {0:#04x}")]
    UnknownType(u8),
    #[error("frame ends too early")]
    Truncated,
    #[error("frame has {actual} bytes, the limit is {max}")]
    TooLarge { actual: usize, max: usize },
}

impl FrameError {
    pub fn close_code(&self) -> CloseCode {
        todo!("close code for frame error")
    }
}

/// A JSON message sent by a client (docs/SPEC.md, section 5.2).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case", deny_unknown_fields)]
pub enum ClientMessage {
    /// Encoded positions that stay attached to nearby text.
    Cursor { anchor: String, head: String },
}

impl ClientMessage {
    pub fn parse(json: &str) -> Result<Self, MessageError> {
        todo!("parse client message")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid message: {0}")]
pub struct MessageError(pub String);

impl MessageError {
    pub fn close_code(&self) -> CloseCode {
        todo!("close code for message error")
    }
}
