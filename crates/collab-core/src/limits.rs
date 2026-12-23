/// Size limits for one document (docs/SPEC.md, section 5.6).
///
/// They apply where an edit first enters: to local edits, and to frames from a
/// client. Everybody has to take an edit that was accepted there, or copies
/// would differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Largest incoming binary frame, including its type byte.
    pub max_frame_bytes: usize,
    /// Largest document text, in UTF-8 bytes.
    pub max_text_bytes: usize,
    /// Largest encoded document state, including traces of deleted text.
    pub max_state_bytes: usize,
    /// Most text blocks in one incoming frame. Placing many blocks at the same
    /// position takes much longer than their size suggests. The same number of
    /// new deletions is allowed, because each one splits the text.
    pub max_frame_blocks: usize,
    /// Most authors in one incoming frame, for the same reason.
    pub max_frame_clients: usize,
    /// Most authors in one document. Loading takes much longer when the text of
    /// very many authors builds on each other.
    pub max_authors: usize,
    /// Incoming frames come from the server, which has already checked them.
    /// Only `max_frame_bytes` applies to them.
    pub trusts_sender: bool,
}

impl Limits {
    /// Limits for a browser. The server may send a whole document in one frame,
    /// and that document can be over the limits if several servers accepted
    /// edits at the same time.
    pub fn for_browser() -> Self {
        let limits = Self::default();
        Self {
            max_frame_bytes: 4 * limits.max_state_bytes,
            trusts_sender: true,
            ..limits
        }
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_frame_bytes: 1024 * 1024,
            max_text_bytes: 512 * 1024,
            max_state_bytes: 2 * 1024 * 1024,
            max_frame_blocks: 10_000,
            max_frame_clients: 1_000,
            max_authors: 10_000,
            trusts_sender: false,
        }
    }
}
