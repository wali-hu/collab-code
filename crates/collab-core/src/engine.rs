#![expect(unused_variables, reason = "not implemented yet")]

use std::sync::Arc;

use yrs::sync::Clock;

use crate::{CloseCode, FrameError, Limits};

/// Replaces the text between `from` and `to` with `insert`.
///
/// Positions count UTF-16 code units, like JavaScript. When several edits are
/// passed together they are sorted, do not overlap, and all refer to the text
/// as it was before the first one. This matches CodeMirror's change format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextEdit {
    pub from: u32,
    pub to: u32,
    pub insert: String,
}

/// The result of an undo or redo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalChange {
    /// Update to send to the other side.
    pub update: Vec<u8>,
    /// The same change for the local editor.
    pub edits: Vec<TextEdit>,
}

/// The result of handling one incoming frame.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Received {
    /// Encoded frame to send back, if any.
    pub reply: Option<Vec<u8>>,
    /// Changes for the local editor.
    pub edits: Vec<TextEdit>,
    /// Set when the other side confirmed that edits up to this number are saved.
    pub acked: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EditError {
    #[error("position is outside the document")]
    OutOfBounds,
    #[error("position is inside a character")]
    SplitsCharacter,
    #[error("document size limit reached")]
    DocumentTooLarge,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ApplyError {
    #[error("invalid update")]
    InvalidUpdate,
    #[error("document size limit reached")]
    DocumentTooLarge,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReceiveError {
    #[error(transparent)]
    Frame(#[from] FrameError),
    #[error(transparent)]
    Apply(#[from] ApplyError),
}

impl ReceiveError {
    pub fn close_code(&self) -> CloseCode {
        todo!("close code for receive error")
    }
}

/// One copy of a document.
///
/// A failed call never changes the document.
pub struct SyncEngine {}

impl SyncEngine {
    /// `client_id` must be unique among all live copies of the document.
    /// `clock` returns milliseconds and is used only to group undo steps.
    pub fn new(client_id: u64, clock: Arc<dyn Clock>) -> Self {
        Self::with_limits(client_id, clock, Limits::default())
    }

    pub fn with_limits(client_id: u64, clock: Arc<dyn Clock>, limits: Limits) -> Self {
        todo!("create engine")
    }

    pub fn text(&self) -> String {
        todo!("read text")
    }

    /// Encoded summary of every edit this copy has seen.
    pub fn state_vector(&self) -> Vec<u8> {
        todo!("encode state vector")
    }

    /// Applies edits made by the local user and returns the update to send.
    pub fn local_edit(&mut self, edits: &[TextEdit]) -> Result<Vec<u8>, EditError> {
        todo!("apply local edit")
    }

    /// Applies an update from another copy and returns the changes for the editor.
    pub fn apply_update(&mut self, update: &[u8]) -> Result<Vec<TextEdit>, ApplyError> {
        todo!("apply remote update")
    }

    /// Handles one incoming binary frame.
    pub fn receive(&mut self, frame: &[u8]) -> Result<Received, ReceiveError> {
        todo!("handle incoming frame")
    }

    /// Reverts the latest local edit. Returns `None` if there is nothing to undo.
    pub fn undo(&mut self) -> Option<LocalChange> {
        todo!("undo")
    }

    /// Reapplies the latest undone edit. Returns `None` if there is nothing to redo.
    pub fn redo(&mut self) -> Option<LocalChange> {
        todo!("redo")
    }
}

/// Index of the first copy whose text differs from the first one, if any.
pub fn first_divergence(copies: &[&SyncEngine]) -> Option<usize> {
    todo!("compare copies")
}
