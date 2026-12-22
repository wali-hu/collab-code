//! R2: an edit may not start or end in the middle of a surrogate pair.

use collab_core::{EditError, TextEdit};
use wasm_bindgen_test::wasm_bindgen_test;

use crate::common::{edit, engine};

/// "a", two emoji of two UTF-16 units each, "b".
/// Positions 2 and 4 are inside an emoji.
const TEXT: &str = "a😀😎b";

#[wasm_bindgen_test(unsupported = test)]
fn r02_edits_around_whole_emoji_are_accepted() {
    let cases = [
        (edit(1, 1, "X"), "aX😀😎b"),
        (edit(3, 3, "X"), "a😀X😎b"),
        (edit(5, 5, "X"), "a😀😎Xb"),
        (edit(3, 3, "🎉"), "a😀🎉😎b"),
        (edit(1, 3, ""), "a😎b"),
        (edit(3, 5, "X"), "a😀Xb"),
        (edit(1, 5, "🎉"), "a🎉b"),
    ];
    for (change, expected) in cases {
        let (mut a, mut b) = (engine(1), engine(2));
        let start = a.local_edit(&[edit(0, 0, TEXT)]).unwrap();
        b.apply_update(&start).unwrap();
        let update = a.local_edit(std::slice::from_ref(&change)).unwrap();
        b.apply_update(&update).unwrap();
        assert_eq!(a.text(), expected, "{change:?}");
        assert_eq!(b.text(), expected, "{change:?}");
    }
}

#[wasm_bindgen_test(unsupported = test)]
fn r02_edit_inside_a_surrogate_pair_is_rejected() {
    let mut a = engine(1);
    a.local_edit(&[edit(0, 0, TEXT)]).unwrap();
    let before = (a.text(), a.state_vector());

    let cases: [&[TextEdit]; 7] = [
        // Insert in the middle.
        &[edit(2, 2, "X")],
        &[edit(4, 4, "🎉")],
        // Delete one half, or start or end in the middle.
        &[edit(1, 2, "")],
        &[edit(2, 3, "")],
        &[edit(2, 5, "X")],
        &[edit(0, 4, "X")],
        // One valid edit does not save the other.
        &[edit(0, 0, "ok"), edit(2, 2, "X")],
    ];
    for edits in cases {
        assert_eq!(
            a.local_edit(edits),
            Err(EditError::SplitsCharacter),
            "{edits:?}"
        );
        assert_eq!((a.text(), a.state_vector()), before, "{edits:?}");
    }
    assert!(a.undo().is_some(), "only the first edit can be undone");
    assert_eq!(a.text(), "");
}
