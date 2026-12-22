use crate::{EditError, TextEdit};

/// The document text in UTF-16, exactly as the local editor shows it.
///
/// yrs stores text in many small blocks, so asking it about one position means
/// walking through them. The mirror answers directly, and keeps the UTF-8 size
/// up to date for the size limit.
#[derive(Debug, Default, Clone)]
pub struct Mirror {
    units: Vec<u16>,
    utf8_len: usize,
    /// Number of characters that take two UTF-16 units, such as emoji.
    pairs: usize,
}

impl Mirror {
    pub fn has_pairs(&self) -> bool {
        self.pairs > 0
    }

    pub fn utf8_len(&self) -> usize {
        self.utf8_len
    }

    pub fn matches(&self, text: &str) -> bool {
        self.utf8_len == text.len() && text.encode_utf16().eq(self.units.iter().copied())
    }

    fn splits_pair(&self, position: usize) -> bool {
        splits_pair(&self.units, position)
    }

    /// Checks that edits are inside the text, in order, and between characters.
    pub fn check(&self, edits: &[TextEdit]) -> Result<(), EditError> {
        let mut previous_end = 0;
        for edit in edits {
            if edit.from < previous_end || edit.to < edit.from {
                return Err(EditError::OutOfBounds);
            }
            if edit.to as usize > self.units.len() {
                return Err(EditError::OutOfBounds);
            }
            previous_end = edit.to;
        }
        if self.splits_character(edits) {
            return Err(EditError::SplitsCharacter);
        }
        Ok(())
    }

    /// Whether any edit starts or ends in the middle of a surrogate pair.
    pub fn splits_character(&self, edits: &[TextEdit]) -> bool {
        edits
            .iter()
            .any(|e| self.splits_pair(e.from as usize) || self.splits_pair(e.to as usize))
    }

    /// UTF-8 size of the text after `edits`, which must have passed `check`.
    pub fn utf8_len_after(&self, edits: &[TextEdit]) -> usize {
        edits.iter().fold(self.utf8_len, |total, edit| {
            let removed = &self.units[edit.from as usize..edit.to as usize];
            total + edit.insert.len() - utf8_len(removed)
        })
    }

    /// Applies edits that have passed `check`, in one pass over the text.
    pub fn apply(&mut self, edits: &[TextEdit]) {
        if edits.is_empty() {
            return;
        }
        self.utf8_len = self.utf8_len_after(edits);
        for edit in edits {
            self.pairs -= count_pairs(&self.units[edit.from as usize..edit.to as usize]);
            self.pairs += edit.insert.chars().filter(|c| c.len_utf16() == 2).count();
        }
        let mut units = Vec::with_capacity(self.units.len());
        let mut copied = 0;
        for edit in edits {
            units.extend_from_slice(&self.units[copied..edit.from as usize]);
            units.extend(edit.insert.encode_utf16());
            copied = edit.to as usize;
        }
        units.extend_from_slice(&self.units[copied..]);
        self.units = units;
    }

    /// Makes the mirror equal to `text` and returns the change as one edit.
    pub fn replace_with(&mut self, text: &str) -> Vec<TextEdit> {
        let new: Vec<u16> = text.encode_utf16().collect();
        let old = &self.units;
        let mut start = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
        if splits_pair(old, start) || splits_pair(&new, start) {
            start -= 1;
        }
        let longest_tail = old.len().min(new.len()) - start;
        let mut tail = old
            .iter()
            .rev()
            .zip(new.iter().rev())
            .take(longest_tail)
            .take_while(|(a, b)| a == b)
            .count();
        if splits_pair(old, old.len() - tail) || splits_pair(&new, new.len() - tail) {
            tail -= 1;
        }
        let (old_end, new_end) = (old.len() - tail, new.len() - tail);
        if start == old_end && start == new_end {
            return Vec::new();
        }
        let edit = TextEdit {
            from: start as u32,
            to: old_end as u32,
            insert: String::from_utf16_lossy(&new[start..new_end]),
        };
        self.pairs = count_pairs(&new);
        self.units = new;
        self.utf8_len = text.len();
        vec![edit]
    }
}

fn is_high(unit: &u16) -> bool {
    (0xd800..0xdc00).contains(unit)
}

/// Counts complete pairs. The text itself never contains half of one.
fn count_pairs(units: &[u16]) -> usize {
    units.iter().filter(|unit| is_high(unit)).count()
}

fn splits_pair(units: &[u16], position: usize) -> bool {
    let is_low = |unit: &u16| (0xdc00..0xe000).contains(unit);
    position > 0
        && units.get(position - 1).is_some_and(is_high)
        && units.get(position).is_some_and(is_low)
}

fn utf8_len(units: &[u16]) -> usize {
    char::decode_utf16(units.iter().copied())
        .map(|c| c.map_or(3, char::len_utf8))
        .sum()
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #[test]
        fn replace_with_returns_an_edit_that_leads_to_the_new_text(
            old in "[a😀😎é]{0,8}",
            new in "[a😀😎é]{0,8}",
        ) {
            let mut mirror = Mirror::default();
            mirror.replace_with(&old);
            let mut patched = Mirror::default();
            patched.replace_with(&old);

            let edits = mirror.replace_with(&new);
            prop_assert_eq!(patched.check(&edits), Ok(()));
            patched.apply(&edits);
            prop_assert!(patched.matches(&new), "{:?}", patched);
            prop_assert!(mirror.matches(&new));
        }
    }
}
