//! R11: a cursor stays next to the same character.

use wasm_bindgen_test::wasm_bindgen_test;

use crate::common::{edit, engine};

#[wasm_bindgen_test(unsupported = test)]
fn r11_a_cursor_stays_next_to_the_same_character_on_every_copy() {
    let (mut a, mut b) = (engine(1), engine(2));
    let update = a.local_edit(&[edit(0, 0, "ab😀cd")]).unwrap();
    b.apply_update(&update).unwrap();
    // Before "c", behind the emoji.
    let cursor = a.cursor_at(4).unwrap();
    assert_eq!(b.cursor_position(&cursor), Some(4));

    let update = b
        .local_edit(&[edit(0, 1, "é😎!"), edit(5, 5, "end")])
        .unwrap();
    a.apply_update(&update).unwrap();
    assert_eq!(a.text(), "é😎!b😀cendd");
    for copy in [&a, &b] {
        assert_eq!(copy.cursor_position(&cursor), Some(7));
    }

    // If the text around it is deleted, the cursor moves to that place.
    let update = b.local_edit(&[edit(4, 11, "")]).unwrap();
    a.apply_update(&update).unwrap();
    assert_eq!(a.text(), "é😎!d");
    for copy in [&a, &b] {
        assert_eq!(copy.cursor_position(&cursor), Some(4));
    }
}

#[wasm_bindgen_test(unsupported = test)]
fn r11_cursors_work_at_both_ends_and_in_an_empty_text() {
    let mut engine = engine(1);
    let cursor = engine.cursor_at(0).unwrap();
    assert_eq!(engine.cursor_position(&cursor), Some(0));
    engine.local_edit(&[edit(0, 0, "abc")]).unwrap();
    for position in [0, 3] {
        let cursor = engine.cursor_at(position).unwrap();
        assert_eq!(engine.cursor_position(&cursor), Some(position));
    }
}

#[wasm_bindgen_test(unsupported = test)]
fn r11_invalid_cursors_have_no_position() {
    let mut engine = engine(1);
    engine.local_edit(&[edit(0, 0, "a😀")]).unwrap();
    assert_eq!(engine.cursor_at(2), None, "inside the emoji");
    assert_eq!(engine.cursor_at(4), None, "beyond the end");

    let mut unknown = crate::common::engine(2);
    unknown.local_edit(&[edit(0, 0, "other")]).unwrap();
    let unknown = unknown.cursor_at(3).unwrap();
    assert_eq!(engine.cursor_position(&unknown), None);
    let valid = engine.cursor_at(1).unwrap();
    assert_eq!(engine.cursor_position(&valid[..valid.len() - 1]), None);
    for bytes in [&[][..], &[0xff; 3], &[0xff; 40], &[0; 40]] {
        assert_eq!(engine.cursor_position(bytes), None, "{bytes:?}");
    }
}
