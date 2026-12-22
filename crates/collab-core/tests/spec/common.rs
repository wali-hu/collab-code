use std::sync::Arc;

use collab_core::{SyncEngine, TextEdit};

pub fn engine(client_id: u64) -> SyncEngine {
    SyncEngine::new(client_id, Arc::new(|| 0_u64))
}

pub fn edit(from: u32, to: u32, insert: &str) -> TextEdit {
    TextEdit {
        from,
        to,
        insert: insert.to_owned(),
    }
}

/// Same as `text.length` in JavaScript.
pub fn js_len(text: &str) -> u32 {
    text.encode_utf16().count() as u32
}

/// Applies edits the way an editor would, independently of the engine.
/// Positions refer to the text before the first edit, so it works backwards.
pub fn apply_like_editor(text: &str, edits: &[TextEdit]) -> String {
    let mut units: Vec<u16> = text.encode_utf16().collect();
    for e in edits.iter().rev() {
        units.splice(e.from as usize..e.to as usize, e.insert.encode_utf16());
    }
    String::from_utf16(&units).expect("edits must not split a character")
}

/// Every position in `text` that is not inside a surrogate pair.
pub fn char_positions(text: &str) -> Vec<u32> {
    let mut at = 0;
    let mut positions = vec![0];
    for c in text.chars() {
        at += c.len_utf16() as u32;
        positions.push(at);
    }
    positions
}

pub const SNIPPETS: [&str; 8] = ["a", "fn main", "\n", "\r\n", "😀", "é", "سلام", "👩‍💻"];

/// Turns three arbitrary numbers into an edit that is valid for `text`.
pub fn edit_from_numbers(text: &str, at: usize, delete: usize, snippet: usize) -> TextEdit {
    let positions = char_positions(text);
    let start = at % positions.len();
    let end = (start + delete % 4).min(positions.len() - 1);
    // One in nine edits only deletes.
    let insert = SNIPPETS.get(snippet % 9).copied().unwrap_or("");
    edit(positions[start], positions[end], insert)
}
