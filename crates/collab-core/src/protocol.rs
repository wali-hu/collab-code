use serde::Deserialize;

/// WebSocket close codes this crate can ask for (docs/SPEC.md, section 5.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum CloseCode {
    FrameTooLarge = 1009,
    Malformed = 4400,
    DocumentTooLarge = 4409,
    TooMuchWork = 4429,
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

const SYNC_REQUEST: u8 = 0x01;
const SYNC_REPLY: u8 = 0x02;
const UPDATE: u8 = 0x03;
const ACK: u8 = 0x04;

impl Frame {
    pub fn encode(&self) -> Vec<u8> {
        let (kind, seq, payload): (u8, Option<u32>, &[u8]) = match self {
            Self::SyncRequest { state_vector } => (SYNC_REQUEST, None, state_vector),
            Self::SyncReply { seq, update } => (SYNC_REPLY, Some(*seq), update),
            Self::Update { seq, update } => (UPDATE, Some(*seq), update),
            Self::Ack { seq } => (ACK, Some(*seq), &[]),
        };
        let mut bytes = Vec::with_capacity(5 + payload.len());
        bytes.push(kind);
        if let Some(seq) = seq {
            bytes.extend(seq.to_le_bytes());
        }
        bytes.extend(payload);
        bytes
    }

    /// Splits a frame into its parts. Payloads are not checked here.
    pub fn decode(bytes: &[u8], max_bytes: usize) -> Result<Self, FrameError> {
        if bytes.len() > max_bytes {
            return Err(FrameError::TooLarge {
                actual: bytes.len(),
                max: max_bytes,
            });
        }
        let (&kind, rest) = bytes.split_first().ok_or(FrameError::Empty)?;
        if kind == SYNC_REQUEST {
            return Ok(Self::SyncRequest {
                state_vector: rest.to_vec(),
            });
        }
        if !matches!(kind, SYNC_REPLY | UPDATE | ACK) {
            return Err(FrameError::UnknownType(kind));
        }
        let (seq, payload) = rest.split_first_chunk().ok_or(FrameError::Truncated)?;
        let seq = u32::from_le_bytes(*seq);
        match kind {
            SYNC_REPLY => Ok(Self::SyncReply {
                seq,
                update: payload.to_vec(),
            }),
            UPDATE => Ok(Self::Update {
                seq,
                update: payload.to_vec(),
            }),
            _ if payload.is_empty() => Ok(Self::Ack { seq }),
            _ => Err(FrameError::TrailingData),
        }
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
    #[error("frame has unexpected data at the end")]
    TrailingData,
    #[error("frame has {actual} bytes, the limit is {max}")]
    TooLarge { actual: usize, max: usize },
}

impl FrameError {
    pub fn close_code(&self) -> CloseCode {
        match self {
            Self::TooLarge { .. } => CloseCode::FrameTooLarge,
            Self::Empty | Self::UnknownType(_) | Self::Truncated | Self::TrailingData => {
                CloseCode::Malformed
            }
        }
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
        serde_json::from_str(json).map_err(|error| MessageError(error.to_string()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid message: {0}")]
pub struct MessageError(pub String);

impl MessageError {
    pub fn close_code(&self) -> CloseCode {
        CloseCode::Malformed
    }
}
