/// Size limits for one document (docs/SPEC.md, section 5.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Largest incoming binary frame, including its type byte.
    pub max_frame_bytes: usize,
    /// Largest document text, in UTF-8 bytes.
    pub max_text_bytes: usize,
    /// Largest encoded document state, including traces of deleted text.
    pub max_state_bytes: usize,
    /// Most text blocks in one incoming frame. Placing many blocks at the same
    /// position takes much longer than their size suggests.
    pub max_frame_blocks: usize,
    /// Most authors in one incoming frame, for the same reason.
    pub max_frame_clients: usize,
}

impl Limits {
    /// Limits for a browser. The server may send a whole document in one frame,
    /// so incoming frames can be larger than those the server accepts, and can
    /// contain any number of blocks and authors.
    pub fn for_browser() -> Self {
        let limits = Self::default();
        Self {
            // One type byte and a four-byte number come before the document.
            max_frame_bytes: limits.max_state_bytes + 5,
            max_frame_blocks: usize::MAX,
            max_frame_clients: usize::MAX,
            ..limits
        }
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_frame_bytes: 1024 * 1024,
            max_text_bytes: 512 * 1024,
            max_state_bytes: 8 * 1024 * 1024,
            max_frame_blocks: 10_000,
            max_frame_clients: 1_000,
        }
    }
}
