use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use yrs::sync::Clock;
use yrs::types::Delta;
use yrs::undo::{Options as UndoOptions, UndoManager};
use yrs::updates::decoder::Decode;
use yrs::updates::encoder::Encode;
use yrs::{
    Any, Assoc, ClientID, Doc, GetString, IndexedSequence, Observable, OffsetKind, Options, Out,
    ReadTxn, StateVector, StickyIndex, Text, TextRef, Transact, TransactionMut, Update, WriteTxn,
};

use crate::deleted::Deleted;
use crate::mirror::Mirror;
use crate::waiting::Waiting;
use crate::wire::{self, Contents, MAX_CLIENT_ID, Stretch, TEXT_NAME};
use crate::{CloseCode, Frame, FrameError, Limits};

/// Marks transactions that undo may revert.
const LOCAL: &str = "local";
/// Edits made within this time are undone together.
const UNDO_GROUP_MILLIS: u64 = 500;
/// Upper limit for how much one part of an update can grow the stored state
/// beyond its own bytes: it can split two existing blocks, and each split adds
/// a new header with two neighbour IDs.
const SPLIT_OVERHEAD_BYTES: usize = 80;

/// Frames with more blocks or new deletions than this are tried in slices of this
/// size first, so that a slow one can be given up in between.
const SLICE: usize = 32;

/// Local edits stop at this clock, half of what the format allows. Only a forged
/// update can bring a clock this far. A new copy with a new client ID can edit.
const MAX_LOCAL_CLOCK: u32 = 1 << 30;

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
    /// The update builds on edits this copy does not have, so it is not part of
    /// the document and must not be confirmed as saved. Neither may later edits
    /// of the same sender, until a sync has brought what is missing.
    pub waiting: bool,
    /// Updates that became part of the document, in order. The server saves them
    /// and sends them on. Empty if the frame contained nothing new.
    pub applied: Vec<Vec<u8>>,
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
    #[error("frame needs too much processing time")]
    OutOfTime,
}

impl ReceiveError {
    pub fn close_code(&self) -> CloseCode {
        match self {
            Self::Frame(error) => error.close_code(),
            Self::Apply(ApplyError::InvalidUpdate) => CloseCode::Malformed,
            Self::Apply(ApplyError::DocumentTooLarge) => CloseCode::DocumentTooLarge,
            Self::OutOfTime => CloseCode::TooMuchWork,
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
    clock: Arc<dyn Clock>,
    mirror: Mirror,
    /// Text changes of the latest transaction, written by a yrs observer.
    observed: Arc<Mutex<Vec<TextEdit>>>,
    /// Upper limit for the encoded size of the document. Measuring the real
    /// size means encoding everything, so that happens only near the limit.
    state_bytes: usize,
    client_id: u64,
    /// The state vector: how far this copy has seen each client's edits.
    known: HashMap<u64, u32>,
    deleted: Deleted,
    waiting: Waiting,
    /// Undo may keep deleted text in `doc`. The undo and redo stacks do not tell
    /// when that ends, so this is never reset.
    was_edited_here: bool,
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
            timestamp: Arc::clone(&clock),
            init_undo_stack: Vec::new(),
            init_redo_stack: Vec::new(),
        });
        undo.expand_scope(&doc, &text);

        Self {
            doc,
            text,
            undo,
            limits,
            clock,
            mirror: Mirror::default(),
            observed,
            state_bytes: 0,
            client_id,
            known: HashMap::new(),
            deleted: Deleted::default(),
            waiting: Waiting::default(),
            was_edited_here: false,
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
        if self.local_clock_is_used_up() {
            return Err(EditError::DocumentTooLarge);
        }
        if !self.may_have_length(self.mirror.utf8_len_after(edits)) {
            return Err(EditError::DocumentTooLarge);
        }
        let is_new_author = !self.known.contains_key(&self.client_id);
        if is_new_author && self.known.len() >= self.limits.max_authors {
            return Err(EditError::DocumentTooLarge);
        }
        let inserted: usize = edits.iter().map(|e| e.insert.len()).sum();
        // An edit is at most one insertion and one deletion.
        let growth = inserted + 2 * edits.len() * SPLIT_OVERHEAD_BYTES;
        if !self.state_has_room_for(growth) {
            let write = |copy: &Doc, text: &TextRef| {
                write_edits(text, &mut copy.transact_mut(), edits);
                Ok(())
            };
            if !matches!(self.try_on_copy(write), Ok((_, true))) {
                return Err(EditError::DocumentTooLarge);
            }
        }

        self.was_edited_here = true;
        let mut txn = self.doc.transact_mut_with(LOCAL);
        write_edits(&self.text, &mut txn, edits);
        let update = txn.encode_update_v1();
        drop(txn);

        self.mirror.apply(edits);
        self.note_local_update(&update);
        // The update lists every deleted range, which can be more than expected
        // if the text had many authors.
        self.state_bytes += growth.max(update.len() + 2 * edits.len() * SPLIT_OVERHEAD_BYTES);
        Ok(update)
    }

    /// Same as [`SyncEngine::apply_accepted`], but returns only the changes for
    /// the editor.
    pub fn apply_update(&mut self, update: &[u8]) -> Result<Vec<TextEdit>, ApplyError> {
        self.apply_accepted(update).map(|received| received.edits)
    }

    /// Applies an update that a server has already accepted. Size limits do not
    /// apply, because every copy has to end up with the same edits.
    ///
    /// An update that builds on missing edits is kept and applied after them.
    pub fn apply_accepted(&mut self, update: &[u8]) -> Result<Received, ApplyError> {
        let contents = wire::check_update(update).map_err(|_| ApplyError::InvalidUpdate)?;
        let missing = self.missing_for(&contents);
        if !missing.is_empty() {
            self.waiting.add(update, contents, &missing);
            return Ok(Received {
                waiting: true,
                ..Received::default()
            });
        }
        let mut batch = self.waiting.take_ready_after(&contents);
        if self.has_news(&contents) {
            batch.insert(0, (update.to_vec(), contents));
        }
        self.integrate(batch)
    }

    /// Applies an update from a client, within all limits.
    ///
    /// An update that builds on missing edits is not kept. Its cost would fall on
    /// whoever sends the missing edits.
    fn apply_from_client(
        &mut self,
        update: Vec<u8>,
        budget_millis: Option<u64>,
    ) -> Result<Received, ReceiveError> {
        let contents = wire::check_update(&update).map_err(|_| ApplyError::InvalidUpdate)?;
        if contents.blocks > self.limits.max_frame_blocks
            || contents.reaches.len() > self.limits.max_frame_clients
        {
            return Err(ApplyError::DocumentTooLarge.into());
        }
        if !self.missing_for(&contents).is_empty() {
            return Ok(Received {
                waiting: true,
                ..Received::default()
            });
        }
        if !self.has_news(&contents) {
            return Ok(Received::default());
        }
        let new_authors = self.count_new_authors(&contents);
        let new_deletions = self.count_new_deletions(&contents);
        if new_deletions > self.limits.max_frame_blocks
            || (new_authors > 0 && self.known.len() + new_authors > self.limits.max_authors)
        {
            return Err(ApplyError::DocumentTooLarge.into());
        }
        if let Some(budget) = budget_millis
            && contents.blocks + new_deletions > SLICE
        {
            // Applying it to the real document takes as long again.
            self.try_in_slices(&update, budget / 2)?;
        }
        self.check_size_with(&update, &contents)?;
        // Accepted updates from elsewhere may have waited for this one.
        let released = self.waiting.take_ready_after(&contents);
        let mut batch = vec![(update, contents)];
        batch.extend(released);
        Ok(self.integrate(batch)?)
    }

    /// Applies an update to a copy, unless that takes too long.
    fn try_in_slices(&self, update: &[u8], budget_millis: u64) -> Result<(), ReceiveError> {
        let start = self.clock.now();
        let slices = wire::split_update(update, SLICE).map_err(|_| ApplyError::InvalidUpdate)?;
        let (copy, _) = new_document(MAX_CLIENT_ID);
        apply_to(
            &copy,
            decode(&self.encoded_since(&StateVector::default())?)?,
        )?;
        for slice in slices {
            if self.clock.now().saturating_sub(start) >= budget_millis {
                return Err(ReceiveError::OutOfTime);
            }
            apply_to(&copy, decode(&slice)?)?;
        }
        Ok(())
    }

    fn count_new_authors(&self, contents: &Contents) -> usize {
        let authors = contents.reaches.keys();
        authors.filter(|c| !self.known.contains_key(c)).count()
    }

    /// Number of authors that a frame would add to the document. Returns 0 for a
    /// frame that is going to be refused as malformed.
    pub fn new_authors_in(&self, frame: &[u8]) -> usize {
        match Frame::decode(frame, self.limits.max_frame_bytes) {
            Ok(Frame::SyncReply { update, .. } | Frame::Update { update, .. }) => {
                wire::check_update(&update).map_or(0, |c| self.count_new_authors(&c))
            }
            _ => 0,
        }
    }

    /// Whether everything in an update is part of this document. An update that
    /// waits for missing edits is not.
    pub fn contains(&self, update: &[u8]) -> Result<bool, ApplyError> {
        let contents = wire::check_update(update).map_err(|_| ApplyError::InvalidUpdate)?;
        Ok(self.missing_for(&contents).is_empty() && !self.has_news(&contents))
    }

    /// Describes this copy for [`SyncEngine::repair_answer`]. The state vector
    /// alone does not show which characters are deleted.
    pub fn repair_request(&self) -> Vec<u8> {
        let fingerprint = self.deleted.fingerprint().to_le_bytes();
        [&fingerprint[..], &self.state_vector()].concat()
    }

    /// What the sender of a repair request is missing. Returns `None` if that is
    /// nothing, or if the request is malformed.
    pub fn repair_answer(&self, request: &[u8]) -> Option<Vec<u8>> {
        let (fingerprint, state_vector) = request.split_first_chunk()?;
        wire::check_state_vector(state_vector).ok()?;
        let theirs = StateVector::decode_v1(state_vector).ok()?;
        let has_all = |(&client, clock): (&u64, &u32)| theirs.get(&ClientID::new(client)) >= *clock;
        if self.known.iter().all(has_all)
            && u64::from_le_bytes(*fingerprint) == self.deleted.fingerprint()
        {
            return None;
        }
        self.encoded_since(&theirs).ok()
    }

    /// Clients whose earlier edits are missing here, and the clocks needed.
    fn missing_for(&self, contents: &Contents) -> Vec<(u64, u32)> {
        let needs = contents.needs.iter().map(|(&c, &clock)| (c, clock));
        needs
            .filter(|&(client, clock)| self.known_clock(client) < clock)
            .collect()
    }

    fn known_clock(&self, client: u64) -> u32 {
        self.known.get(&client).copied().unwrap_or(0)
    }

    fn has_news(&self, contents: &Contents) -> bool {
        let mut reaches = contents.reaches.iter();
        reaches.any(|(&client, &clock)| self.known_clock(client) < clock)
            || contents.deletions.iter().any(|d| !self.deleted.contains(d))
    }

    /// Text that arrives as deleted never becomes part of the visible text, so
    /// its deletion costs nothing.
    fn count_new_deletions(&self, contents: &Contents) -> usize {
        let mut arrives_deleted = Deleted::default();
        for stretch in self.new_deleted_blocks(contents) {
            arrives_deleted.insert(&stretch);
        }
        let deletions = contents.deletions.iter();
        deletions
            .filter(|d| !self.deleted.contains(d) && !arrives_deleted.contains(d))
            .count()
    }

    /// yrs ignores blocks it already has, even if they are now marked as deleted.
    fn new_deleted_blocks(&self, contents: &Contents) -> Vec<Stretch> {
        let blocks = contents.deleted_blocks.iter().map(|block| Stretch {
            start: block.start.max(self.known_clock(block.client)),
            ..*block
        });
        blocks.filter(|block| block.start < block.end).collect()
    }

    /// Gives yrs updates that have passed all checks, in one transaction.
    fn integrate(&mut self, batch: Vec<(Vec<u8>, Contents)>) -> Result<Received, ApplyError> {
        if batch.is_empty() {
            return Ok(Received::default());
        }
        let decoded = batch
            .iter()
            .map(|(update, _)| decode(update))
            .collect::<Result<Vec<_>, _>>()?;
        self.clear_observed();
        let mut txn = self.doc.transact_mut();
        let mut result = Ok(());
        for update in decoded {
            result = result.and(txn.apply_update(update));
        }
        // Neither can happen after the checks in `wire`: yrs refusing an update
        // or holding part of it back. This is a second barrier.
        let held_back = txn.prune_pending().is_some();
        drop(txn);
        let edits = self.take_edits();
        if held_back || result.is_err() {
            let actual = self.doc.transact().state_vector();
            self.known = actual.iter().map(|(c, &n)| (c.get(), n)).collect();
            return Err(ApplyError::InvalidUpdate);
        }
        let mut applied = Vec::with_capacity(batch.len());
        for (update, contents) in batch {
            // The same update can have waited more than once.
            if self.has_news(&contents) {
                self.state_bytes += growth(&update, &contents);
                self.note_contents(&contents);
                applied.push(update);
            }
        }
        Ok(Received {
            edits,
            applied,
            ..Received::default()
        })
    }

    fn note_contents(&mut self, contents: &Contents) {
        for stretch in self.new_deleted_blocks(contents) {
            self.deleted.insert(&stretch);
        }
        for stretch in &contents.deletions {
            self.deleted.insert(stretch);
        }
        for (&client, &clock) in &contents.reaches {
            let known = self.known.entry(client).or_default();
            *known = clock.max(*known);
        }
    }

    fn note_local_update(&mut self, update: &[u8]) {
        match wire::check_update(update) {
            Ok(contents) => self.note_contents(&contents),
            Err(_) => debug_assert!(false, "local edits only produce valid updates"),
        }
    }

    fn local_clock_is_used_up(&self) -> bool {
        self.known.get(&self.client_id) > Some(&MAX_LOCAL_CLOCK)
    }

    /// Handles one incoming binary frame.
    pub fn receive(&mut self, frame: &[u8]) -> Result<Received, ReceiveError> {
        self.receive_frame(frame, None)
    }

    /// Same as [`SyncEngine::receive`], but gives up with
    /// [`ReceiveError::OutOfTime`] when handling the frame takes longer than
    /// `budget_millis` on the engine's clock. The document is then unchanged.
    pub fn receive_within(
        &mut self,
        frame: &[u8],
        budget_millis: u64,
    ) -> Result<Received, ReceiveError> {
        self.receive_frame(frame, Some(budget_millis))
    }

    fn receive_frame(
        &mut self,
        frame: &[u8],
        budget_millis: Option<u64>,
    ) -> Result<Received, ReceiveError> {
        match Frame::decode(frame, self.limits.max_frame_bytes)? {
            Frame::SyncRequest { state_vector } => {
                wire::check_state_vector(&state_vector).map_err(|_| ApplyError::InvalidUpdate)?;
                let known =
                    StateVector::decode_v1(&state_vector).map_err(|_| ApplyError::InvalidUpdate)?;
                let update = self.encoded_since(&known)?;
                Ok(Received {
                    reply: Some(Frame::SyncReply { seq: 0, update }.encode()),
                    ..Received::default()
                })
            }
            Frame::SyncReply { update, .. } | Frame::Update { update, .. } => {
                let mut received = if self.limits.trusts_sender {
                    self.apply_accepted(&update)?
                } else {
                    self.apply_from_client(update, budget_millis)?
                };
                if received.waiting {
                    let state_vector = self.state_vector();
                    received.reply = Some(Frame::SyncRequest { state_vector }.encode());
                }
                Ok(received)
            }
            Frame::Ack { seq } => Ok(Received {
                acked: Some(seq),
                ..Received::default()
            }),
        }
    }

    /// Describes a cursor so that it stays next to the same character while the
    /// text changes, on every copy. Returns `None` if `position` is outside the
    /// text or inside a character.
    pub fn cursor_at(&self, position: u32) -> Option<Vec<u8>> {
        let here = TextEdit {
            from: position,
            to: position,
            insert: String::new(),
        };
        self.mirror.check(&[here]).ok()?;
        let txn = self.doc.transact();
        let index = self.text.sticky_index(&txn, position, Assoc::After)?;
        Some(index.encode_v1())
    }

    /// Current position of a cursor from [`SyncEngine::cursor_at`]. Returns
    /// `None` if it is malformed or builds on edits this copy does not have.
    pub fn cursor_position(&self, cursor: &[u8]) -> Option<u32> {
        // Cursors come from other people, so yrs only gets checked ones.
        if let Some((client, clock)) = wire::check_cursor(cursor).ok()?
            && self.known_clock(client) <= clock
        {
            return None;
        }
        let index = StickyIndex::decode_v1(cursor).ok()?;
        Some(index.get_offset(&self.doc.transact())?.index)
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
        if self.local_clock_is_used_up() {
            return None;
        }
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
        self.note_local_update(&update);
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

    /// Everything that a copy with the state vector `known` is missing.
    ///
    /// Undo keeps deleted text in this document. Nobody else needs it, and it can
    /// be much larger than the document, so it is left out by way of a copy.
    fn encoded_since(&self, known: &StateVector) -> Result<Vec<u8>, ApplyError> {
        if !self.was_edited_here {
            return Ok(self.doc.transact().encode_state_as_update_v1(known));
        }
        let (copy, _) = new_document(MAX_CLIENT_ID);
        apply_to(&copy, decode(&encode(&self.doc))?)?;
        let update = copy.transact().encode_state_as_update_v1(known);
        Ok(update)
    }

    fn state_has_room_for(&mut self, growth: usize) -> bool {
        if self.state_bytes + growth > self.limits.max_state_bytes {
            match self.encoded_since(&StateVector::default()) {
                Ok(state) => self.state_bytes = state.len(),
                Err(_) => return false,
            }
        }
        self.state_bytes + growth <= self.limits.max_state_bytes
    }

    /// Servers that accept edits at the same time can bring a document over the
    /// limit. Then the text may still shrink, but not grow.
    fn may_have_length(&self, utf8_len: usize) -> bool {
        utf8_len <= self.limits.max_text_bytes.max(self.mirror.utf8_len())
    }

    /// Refuses an update that would make the document too large.
    fn check_size_with(&mut self, update: &[u8], contents: &Contents) -> Result<(), ApplyError> {
        if self.mirror.utf8_len() + update.len() <= self.limits.max_text_bytes
            && self.state_has_room_for(growth(update, contents))
        {
            return Ok(());
        }
        // Close to a limit: try the update and measure the result.
        let decoded = decode(update)?;
        let (utf8_len, state_fits) = self.try_on_copy(|copy, _| apply_to(copy, decoded))?;
        if !self.may_have_length(utf8_len) || !state_fits {
            return Err(ApplyError::DocumentTooLarge);
        }
        Ok(())
    }

    /// Makes a change on a copy. Returns the length of the text afterwards and
    /// whether the state limit allows the change. A change that does not make the
    /// state larger is always allowed.
    fn try_on_copy(
        &self,
        change: impl FnOnce(&Doc, &TextRef) -> Result<(), ApplyError>,
    ) -> Result<(usize, bool), ApplyError> {
        let state = self.encoded_since(&StateVector::default())?;
        let (copy, text) = new_document(MAX_CLIENT_ID);
        apply_to(&copy, decode(&state)?)?;
        // The copy joins pieces of text that are still split in this document,
        // so it shows the growth but not the size.
        let before = encode(&copy).len();
        change(&copy, &text)?;
        let added = encode(&copy).len().saturating_sub(before);
        let utf8_len = text.get_string(&copy.transact()).len();
        let fits = added == 0 || state.len() + added <= self.limits.max_state_bytes;
        Ok((utf8_len, fits))
    }
}

/// Upper limit for how much an update adds to the encoded state.
fn growth(update: &[u8], contents: &Contents) -> usize {
    update.len() + (contents.blocks + contents.deletions.len()) * SPLIT_OVERHEAD_BYTES
}

/// Combines updates that were applied one after the other. Returns them as they
/// are if that does not give a single valid update.
pub fn merge_updates(updates: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
    if updates.len() < 2 {
        return updates;
    }
    match yrs::merge_updates_v1(&updates) {
        Ok(merged) if wire::check_update(&merged).is_ok() => vec![merged],
        _ => updates,
    }
}

fn encode(doc: &Doc) -> Vec<u8> {
    doc.transact()
        .encode_state_as_update_v1(&StateVector::default())
}

fn write_edits(text: &TextRef, txn: &mut TransactionMut, edits: &[TextEdit]) {
    // Backwards, so that earlier positions stay valid.
    for edit in edits.iter().rev() {
        if edit.to > edit.from {
            text.remove_range(txn, edit.from, edit.to - edit.from);
        }
        if !edit.insert.is_empty() {
            text.insert(txn, edit.from, &edit.insert);
        }
    }
}

fn decode(update: &[u8]) -> Result<Update, ApplyError> {
    Update::decode_v1(update).map_err(|_| ApplyError::InvalidUpdate)
}

fn apply_to(doc: &Doc, update: Update) -> Result<(), ApplyError> {
    doc.transact_mut()
        .apply_update(update)
        .map_err(|_| ApplyError::InvalidUpdate)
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
