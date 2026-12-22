//! R7: undo reverts only the user's own edits.

use wasm_bindgen_test::wasm_bindgen_test;

use crate::common::{apply_like_editor, edit, engine};

#[wasm_bindgen_test(unsupported = test)]
fn r07_undo_removes_only_own_text_and_redo_restores_it() {
    let (mut a, mut b) = (engine(1), engine(2));
    let from_a = a.local_edit(&[edit(0, 0, "from A. ")]).unwrap();
    b.apply_update(&from_a).unwrap();
    let from_b = b.local_edit(&[edit(8, 8, "from B.")]).unwrap();
    a.apply_update(&from_b).unwrap();
    assert_eq!(a.text(), "from A. from B.");

    let undone = a.undo().expect("A has an edit to undo");
    assert_eq!(a.text(), "from B.");
    assert_eq!(
        apply_like_editor("from A. from B.", &undone.edits),
        "from B."
    );
    b.apply_update(&undone.update).unwrap();
    assert_eq!(b.text(), "from B.");

    let redone = a.redo().expect("A has an edit to redo");
    assert_eq!(a.text(), "from A. from B.");
    assert_eq!(
        apply_like_editor("from B.", &redone.edits),
        "from A. from B."
    );
    b.apply_update(&redone.update).unwrap();
    assert_eq!(b.text(), "from A. from B.");
}

#[wasm_bindgen_test(unsupported = test)]
fn r07_undo_without_own_edits_does_nothing() {
    let (mut a, mut b) = (engine(1), engine(2));
    let from_a = a.local_edit(&[edit(0, 0, "from A")]).unwrap();
    b.apply_update(&from_a).unwrap();
    let before = b.state_vector();

    assert_eq!(b.undo(), None);
    assert_eq!(b.redo(), None);
    assert_eq!(b.text(), "from A");
    assert_eq!(b.state_vector(), before);
}
