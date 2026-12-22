/// Size limits for one document (docs/SPEC.md, section 5.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Largest incoming binary frame, including its type byte.
    pub max_frame_bytes: usize,
    /// Largest document text, in UTF-8 bytes.
    pub max_text_bytes: usize,
    /// Largest encoded document state, including traces of deleted text.
    pub max_state_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_frame_bytes: 1024 * 1024,
            max_text_bytes: 512 * 1024,
            max_state_bytes: 8 * 1024 * 1024,
        }
    }
}
