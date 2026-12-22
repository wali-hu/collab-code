//! R2: text positions are UTF-16 in the browser and on the server.

use collab_core::EditError;
use wasm_bindgen_test::wasm_bindgen_test;

use crate::common::{edit, engine, js_len};

/// Text and its `length` in JavaScript.
const SAMPLES: [(&str, u32); 5] = [
    ("😀", 2),
    ("é", 1),
    ("e\u{301}", 2),
    ("سلام", 4),
    ("a\r\nb", 4),
];

#[wasm_bindgen_test(unsupported = test)]
fn r02_edits_after_multibyte_text_land_in_the_same_place() {
    for (sample, length) in SAMPLES {
        assert_eq!(js_len(sample), length, "sample table is wrong");
        let (mut a, mut b) = (engine(1), engine(2));
        let start = a
            .local_edit(&[edit(0, 0, &format!("{sample}end"))])
            .unwrap();
        b.apply_update(&start).unwrap();

        let insert = b.local_edit(&[edit(length, length, "X")]).unwrap();
        let shown = a.apply_update(&insert).unwrap();
        assert_eq!(a.text(), format!("{sample}Xend"));
        assert_eq!(b.text(), format!("{sample}Xend"));
        assert_eq!(shown, [edit(length, length, "X")], "change for the editor");

        let delete = a.local_edit(&[edit(length, length + 1, "")]).unwrap();
        let shown = b.apply_update(&delete).unwrap();
        assert_eq!(a.text(), format!("{sample}end"));
        assert_eq!(b.text(), format!("{sample}end"));
        assert_eq!(
            shown,
            [edit(length, length + 1, "")],
            "change for the editor"
        );
    }
}

#[wasm_bindgen_test(unsupported = test)]
fn r02_edits_made_together_use_positions_from_before_the_change() {
    let (mut a, mut b) = (engine(1), engine(2));
    let start = a.local_edit(&[edit(0, 0, "😀 one two")]).unwrap();
    b.apply_update(&start).unwrap();

    // Two cursors: replace "one" and "two" in one step.
    let update = a
        .local_edit(&[edit(3, 6, "first"), edit(7, 10, "second")])
        .unwrap();
    b.apply_update(&update).unwrap();
    assert_eq!(a.text(), "😀 first second");
    assert_eq!(b.text(), "😀 first second");
}

#[wasm_bindgen_test(unsupported = test)]
fn r02_edit_beyond_the_end_is_out_of_bounds() {
    let mut a = engine(1);
    // Two UTF-16 units but four UTF-8 bytes: position 3 is only valid if the
    // engine counts bytes by mistake.
    a.local_edit(&[edit(0, 0, "😀")]).unwrap();
    let before = (a.text(), a.state_vector());

    for bad in [
        edit(3, 3, "X"),
        edit(0, 3, ""),
        edit(u32::MAX, u32::MAX, "X"),
    ] {
        assert_eq!(a.local_edit(&[bad]), Err(EditError::OutOfBounds));
        assert_eq!((a.text(), a.state_vector()), before);
    }
    // One valid and one invalid edit together: neither is applied.
    let mixed = [edit(0, 0, "ok"), edit(3, 3, "X")];
    assert_eq!(a.local_edit(&mixed), Err(EditError::OutOfBounds));
    assert_eq!((a.text(), a.state_vector()), before);
}

#[cfg(not(target_arch = "wasm32"))]
mod properties {
    use proptest::prelude::*;

    use crate::common::{apply_like_editor, edit_from_numbers, engine};

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        #[test]
        fn r02_positions_match_an_independent_utf16_model(
            script in prop::collection::vec(any::<(usize, usize, usize)>(), 1..60)
        ) {
            let mut a = engine(1);
            let mut model = String::new();
            for (at, delete, snippet) in script {
                let change = edit_from_numbers(&model, at, delete, snippet);
                a.local_edit(std::slice::from_ref(&change)).unwrap();
                model = apply_like_editor(&model, &[change]);
                prop_assert_eq!(a.text(), model.as_str());
            }
        }
    }
}
