use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use yrs::sync::Clock;
use yrs::types::Delta;
use yrs::undo::{Options as UndoOptions, UndoManager};
use yrs::updates::decoder::Decode;
use yrs::updates::encoder::Encode;
use yrs::{
    Any, ClientID, Doc, GetString, Observable, OffsetKind, Options, Out, ReadTxn, StateVector,
    Text, TextRef, Transact, Update,
};

use crate::mirror::Mirror;
use crate::wire::{self, MAX_CLIENT_ID, TEXT_NAME};
use crate::{CloseCode, Frame, FrameError, Limits};

/// Marks transactions that undo may revert.
const LOCAL: &str = "local";
/// Edits made within this time are undone together.
const UNDO_GROUP_MILLIS: u64 = 500;
/// Upper limit for how much one part of an update can grow the stored state
/// beyond its own bytes: it can split two existing blocks, and each split adds
/// a new header with two neighbour IDs.
const SPLIT_OVERHEAD_BYTES: usize = 80;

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
    /// The update builds on edits this copy does not have. It is kept and applied
    /// when they arrive. Until then it must not be confirmed as saved.
    pub waiting: bool,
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
        match self {
            Self::Frame(error) => error.close_code(),
            Self::Apply(ApplyError::InvalidUpdate) => CloseCode::Malformed,
            Self::Apply(ApplyError::DocumentTooLarge) => CloseCode::DocumentTooLarge,
        }
    }
}

/// One copy of a document.
///
/// A failed call never changes the document.
pub struct SyncEngine {
    doc: Doc,
    text: TextRef,
    undo: UndoManager<()>,
    limits: Limits,
    mirror: Mirror,
    /// Text changes of the latest transaction, written by a yrs observer.
    observed: Arc<Mutex<Vec<TextEdit>>>,
    /// Upper limit for the encoded size of the document. Measuring the real
    /// size means encoding everything, so that happens only near the limit.
    state_bytes: usize,
    /// Upper limit for text that is held back until missing updates arrive.
    pending_bytes: usize,
}

impl SyncEngine {
    /// `client_id` must be unique among all live copies of the document.
    /// `clock` returns milliseconds and is used only to group undo steps.
    ///
    /// # Panics
    ///
    /// If `client_id` is 2^53 or more.
    pub fn new(client_id: u64, clock: Arc<dyn Clock>) -> Self {
        Self::with_limits(client_id, clock, Limits::default())
    }

    /// Same as [`SyncEngine::new`], with other size limits.
    ///
    /// # Panics
    ///
    /// If `client_id` is 2^53 or more.
    pub fn with_limits(client_id: u64, clock: Arc<dyn Clock>, limits: Limits) -> Self {
        assert!(
            client_id <= MAX_CLIENT_ID,
            "client ID needs more than 53 bits"
        );
        let (doc, text) = new_document(client_id);

        let observed = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&observed);
        text.observe("editor", move |txn, event| {
            *sink.lock().unwrap_or_else(PoisonError::into_inner) = to_edits(event.delta(txn));
        });

        let mut undo = UndoManager::with_options(UndoOptions {
            capture_timeout_millis: UNDO_GROUP_MILLIS,
            tracked_origins: HashSet::from([LOCAL.into()]),
            capture_transaction: None,
            timestamp: clock,
            init_undo_stack: Vec::new(),
            init_redo_stack: Vec::new(),
        });
        undo.expand_scope(&doc, &text);

        Self {
            doc,
            text,
            undo,
            limits,
            mirror: Mirror::default(),
            observed,
            state_bytes: 0,
            pending_bytes: 0,
        }
    }

    pub fn text(&self) -> String {
        self.text.get_string(&self.doc.transact())
    }

    /// Encoded summary of every edit this copy has seen.
    pub fn state_vector(&self) -> Vec<u8> {
        self.doc.transact().state_vector().encode_v1()
    }

    /// Applies edits made by the local user and returns the update to send.
    pub fn local_edit(&mut self, edits: &[TextEdit]) -> Result<Vec<u8>, EditError> {
        self.mirror.check(edits)?;
        if self.mirror.utf8_len_after(edits) > self.limits.max_text_bytes {
            return Err(EditError::DocumentTooLarge);
        }
        let inserted: usize = edits.iter().map(|e| e.insert.len()).sum();
        // An edit is at most one insertion and one deletion.
        let growth = inserted + 2 * edits.len() * SPLIT_OVERHEAD_BYTES;
        if !self.state_has_room_for(growth) {
            return Err(EditError::DocumentTooLarge);
        }

        let mut txn = self.doc.transact_mut_with(LOCAL);
        // Backwards, so that earlier positions stay valid.
        for edit in edits.iter().rev() {
            if edit.to > edit.from {
                self.text
                    .remove_range(&mut txn, edit.from, edit.to - edit.from);
            }
            if !edit.insert.is_empty() {
                self.text.insert(&mut txn, edit.from, &edit.insert);
            }
        }
        let update = txn.encode_update_v1();
        drop(txn);

        self.mirror.apply(edits);
        self.state_bytes += growth;
        Ok(update)
    }

    /// Applies an update from another copy and returns the changes for the editor.
    pub fn apply_update(&mut self, update: &[u8]) -> Result<Vec<TextEdit>, ApplyError> {
        let parts = wire::check_update(update).map_err(|_| ApplyError::InvalidUpdate)?;
        let decoded = Update::decode_v1(update).map_err(|_| ApplyError::InvalidUpdate)?;
        let growth = update.len() + parts * SPLIT_OVERHEAD_BYTES;
        self.check_size_with(update, growth)?;

        self.clear_observed();
        let mut txn = self.doc.transact_mut();
        let result = txn.apply_update(decoded);
        drop(txn);

        self.state_bytes += growth;
        self.pending_bytes = if self.doc.transact().has_missing_updates() {
            self.pending_bytes + update.len()
        } else {
            0
        };
        let edits = self.take_edits();
        // yrs fails here only if a block's parent is not a text. The check
        // above allows no other parent, so this is a second barrier.
        result.map_err(|_| ApplyError::InvalidUpdate)?;
        Ok(edits)
    }

    /// Handles one incoming binary frame.
    pub fn receive(&mut self, frame: &[u8]) -> Result<Received, ReceiveError> {
        match Frame::decode(frame, self.limits.max_frame_bytes)? {
            Frame::SyncRequest { state_vector } => {
                wire::check_state_vector(&state_vector).map_err(|_| ApplyError::InvalidUpdate)?;
                let known =
                    StateVector::decode_v1(&state_vector).map_err(|_| ApplyError::InvalidUpdate)?;
                let update = self.doc.transact().encode_state_as_update_v1(&known);
                Ok(Received {
                    reply: Some(Frame::SyncReply { seq: 0, update }.encode()),
                    ..Received::default()
                })
            }
            Frame::SyncReply { update, .. } | Frame::Update { update, .. } => Ok(Received {
                edits: self.apply_update(&update)?,
                ..Received::default()
            }),
            Frame::Ack { seq } => Ok(Received {
                acked: Some(seq),
                ..Received::default()
            }),
        }
    }

    /// Reverts the latest local edit. Returns `None` if there is nothing to undo.
    ///
    /// Undo can bring back deleted text and so exceed the size limit. The
    /// server then refuses the update, like any other update that is too large.
    pub fn undo(&mut self) -> Option<LocalChange> {
        self.change_history(UndoManager::undo_blocking)
    }

    /// Reapplies the latest undone edit. Returns `None` if there is nothing to redo.
    pub fn redo(&mut self) -> Option<LocalChange> {
        self.change_history(UndoManager::redo_blocking)
    }

    fn change_history(&mut self, action: fn(&mut UndoManager<()>) -> bool) -> Option<LocalChange> {
        const KEY: &str = "history";
        let updates = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&updates);
        // Fails only while a transaction is open, and none is.
        self.doc
            .observe_update_v1(KEY, move |_, event| {
                sink.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(event.update.clone());
            })
            .ok()?;
        self.clear_observed();
        let changed = action(&mut self.undo);
        self.doc.unobserve_update_v1(KEY).ok()?;

        let updates = std::mem::take(&mut *updates.lock().unwrap_or_else(PoisonError::into_inner));
        let edits = self.take_edits();
        if !changed {
            return None;
        }
        let update = yrs::merge_updates_v1(&updates).ok()?;
        self.state_bytes += update.len() + (1 + edits.len()) * 2 * SPLIT_OVERHEAD_BYTES;
        Some(LocalChange { update, edits })
    }

    fn clear_observed(&self) {
        self.observed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }

    /// Moves the observed changes into the mirror and returns them.
    ///
    /// A modified client can split an emoji, and yrs then turns both halves
    /// into U+FFFD without reporting it as a change. Documents that contain such
    /// characters are therefore compared with the real text every time.
    fn take_edits(&mut self) -> Vec<TextEdit> {
        let edits =
            std::mem::take(&mut *self.observed.lock().unwrap_or_else(PoisonError::into_inner));
        if self.mirror.check(&edits).is_err() {
            return self.mirror.replace_with(&self.text());
        }
        if !self.mirror.has_pairs() {
            self.mirror.apply(&edits);
            return edits;
        }
        let text = self.text();
        let mut expected = self.mirror.clone();
        expected.apply(&edits);
        if !expected.matches(&text) {
            return self.mirror.replace_with(&text);
        }
        self.mirror = expected;
        edits
    }

    fn encoded_state(&self) -> Vec<u8> {
        self.doc
            .transact()
            .encode_state_as_update_v1(&StateVector::default())
    }

    fn state_has_room_for(&mut self, growth: usize) -> bool {
        if self.state_bytes + growth > self.limits.max_state_bytes {
            self.state_bytes = self.encoded_state().len();
        }
        self.state_bytes + growth <= self.limits.max_state_bytes
    }

    /// Refuses an update that would make the document too large.
    fn check_size_with(&mut self, update: &[u8], growth: usize) -> Result<(), ApplyError> {
        let text_bytes = self.mirror.utf8_len() + self.pending_bytes + update.len();
        if text_bytes <= self.limits.max_text_bytes && self.state_has_room_for(growth) {
            return Ok(());
        }
        // Close to a limit: try the update on a copy and measure the result.
        let (copy, text) = new_document(MAX_CLIENT_ID);
        let mut txn = copy.transact_mut();
        for bytes in [&self.encoded_state()[..], update] {
            let decoded = Update::decode_v1(bytes).map_err(|_| ApplyError::InvalidUpdate)?;
            txn.apply_update(decoded)
                .map_err(|_| ApplyError::InvalidUpdate)?;
        }
        drop(txn);
        let txn = copy.transact();
        let state = txn.encode_state_as_update_v1(&StateVector::default());
        if text.get_string(&txn).len() > self.limits.max_text_bytes
            || state.len() > self.limits.max_state_bytes
        {
            return Err(ApplyError::DocumentTooLarge);
        }
        Ok(())
    }
}

/// Index of the first copy whose text differs from the first one, if any.
pub fn first_divergence(copies: &[&SyncEngine]) -> Option<usize> {
    let (first, rest) = copies.split_first()?;
    let expected = first.text();
    rest.iter()
        .position(|copy| copy.text() != expected)
        .map(|index| index + 1)
}

fn new_document(client_id: u64) -> (Doc, TextRef) {
    let doc = Doc::with_options(Options {
        offset_kind: OffsetKind::Utf16,
        ..Options::with_client_id(ClientID::new(client_id))
    });
    let text = doc.get_or_insert_text(TEXT_NAME);
    (doc, text)
}

/// Converts a yrs change description into edits. yrs describes a walk through
/// the text, while edits use positions from before the change.
fn to_edits(delta: &[Delta]) -> Vec<TextEdit> {
    let mut edits: Vec<TextEdit> = Vec::new();
    let mut position = 0;
    for step in delta {
        let (removed, inserted) = match step {
            Delta::Retain(length, _) => {
                position += length;
                continue;
            }
            Delta::Deleted(length) => (*length, ""),
            Delta::Inserted(Out::Any(Any::String(text)), _) => (0, &**text),
            // Only text gets past the check in `wire`.
            Delta::Inserted(..) => continue,
        };
        match edits.last_mut() {
            Some(last) if last.to == position => {
                last.to += removed;
                last.insert.push_str(inserted);
            }
            _ => edits.push(TextEdit {
                from: position,
                to: position + removed,
                insert: inserted.to_owned(),
            }),
        }
        position += removed;
    }
    edits
}
