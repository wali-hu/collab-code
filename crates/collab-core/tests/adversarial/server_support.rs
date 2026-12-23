//! What the server needs besides handling frames.

use collab_core::{Frame, SyncEngine, first_divergence, merge_updates};
use wasm_bindgen_test::wasm_bindgen_test;

use crate::common::{edit, engine};
use crate::wire::{number, string, text_block, update};

/// One exchange as it happens between two servers. Returns the answers.
fn repair(a: &mut SyncEngine, b: &mut SyncEngine) -> [bool; 2] {
    let answers = [
        b.repair_answer(&a.repair_request()),
        a.repair_answer(&b.repair_request()),
    ];
    let sent = answers.each_ref().map(Option::is_some);
    for (copy, answer) in [a, b].into_iter().zip(answers) {
        if let Some(answer) = answer {
            copy.apply_accepted(&answer).unwrap();
        }
    }
    sent
}

/// A lost deletion does not show in the state vector.
#[wasm_bindgen_test(unsupported = test)]
fn repair_brings_lost_edits_and_deletions_and_then_stays_silent() {
    let (mut a, mut b) = (engine(1), engine(2));
    assert_eq!(repair(&mut a, &mut b), [false, false]);
    let first = a.local_edit(&[edit(0, 0, "hello world")]).unwrap();
    b.apply_accepted(&first).unwrap();
    assert_eq!(repair(&mut a, &mut b), [false, false]);

    let _lost = a.local_edit(&[edit(0, 6, "")]).unwrap();
    assert_eq!(a.state_vector(), b.state_vector());
    repair(&mut a, &mut b);
    assert_eq!((a.text(), b.text()), ("world".into(), "world".into()));
    assert_eq!(repair(&mut a, &mut b), [false, false]);

    let _lost = b.local_edit(&[edit(5, 5, "!")]).unwrap();
    let _lost = a.local_edit(&[edit(0, 0, "my ")]).unwrap();
    repair(&mut a, &mut b);
    assert_eq!(first_divergence(&[&a, &b]), None);
    assert_eq!(repair(&mut a, &mut b), [false, false]);
    for request in [&[][..], &[0; 7], &[0xff; 30]] {
        assert_eq!(a.repair_answer(request), None);
    }
}

/// Compaction deletes only rows that are part of the new state.
#[wasm_bindgen_test(unsupported = test)]
fn a_document_contains_only_what_it_shows() {
    let mut author = engine(8);
    let first = author.local_edit(&[edit(0, 0, "one")]).unwrap();
    let second = author.local_edit(&[edit(3, 3, "two")]).unwrap();
    let deletion = author.local_edit(&[edit(0, 1, "")]).unwrap();
    let mut room = engine(1);
    room.apply_accepted(&second).unwrap();
    assert_eq!(room.contains(&second), Ok(false));
    room.apply_accepted(&first).unwrap();
    assert_eq!(room.contains(&first), Ok(true));
    assert_eq!(room.contains(&second), Ok(true));
    assert_eq!(room.contains(&deletion), Ok(false));
    room.apply_accepted(&deletion).unwrap();
    assert_eq!(room.contains(&deletion), Ok(true));
    assert!(room.contains(&[0xff]).is_err());
}

#[wasm_bindgen_test(unsupported = test)]
fn merged_updates_do_the_same_as_single_ones() {
    let mut rng = fastrand::Rng::with_seed(4);
    let (mut a, mut b) = (engine(1), engine(2));
    let (mut single, mut merged) = (engine(3), engine(4));
    for _ in 0..100 {
        let mut batch = Vec::new();
        for _ in 0..rng.usize(1..10) {
            let (from, to) = if rng.bool() {
                (&mut a, &mut b)
            } else {
                (&mut b, &mut a)
            };
            let length = from.text().len() as u32;
            let at = rng.u32(..=length);
            let end = length.min(at + rng.u32(..3));
            let update = from.local_edit(&[edit(at, end, "xyz")]).unwrap();
            to.apply_accepted(&update).unwrap();
            single.apply_accepted(&update).unwrap();
            batch.push(update);
        }
        let batch = merge_updates(batch);
        assert_eq!(batch.len(), 1);
        merged.apply_accepted(&batch[0]).unwrap();
        assert_eq!(first_divergence(&[&a, &b, &single, &merged]), None);
    }
    // A gap cannot be written as one update that `wire` accepts.
    let block = || [text_block(None, None, "x")];
    let apart = vec![update(9, 0, &block(), &[]), update(9, 5, &block(), &[])];
    assert_eq!(merge_updates(apart.clone()), apart);
    assert!(merge_updates(Vec::new()).is_empty());
}

#[wasm_bindgen_test(unsupported = test)]
fn new_authors_are_counted_before_a_frame_is_applied() {
    let mut room = engine(1);
    let frame = |client| {
        let update = update(client, 0, &[text_block(None, None, "x")], &[]);
        Frame::Update { seq: 1, update }.encode()
    };
    assert_eq!(room.new_authors_in(&frame(9)), 1);
    room.receive(&frame(9)).unwrap();
    assert_eq!(room.new_authors_in(&frame(9)), 0);
    assert_eq!(room.new_authors_in(&frame(10)), 1);
    assert_eq!(room.new_authors_in(&[3, 0]), 0);
}

/// Other people's cursors are bytes from other people.
#[wasm_bindgen_test(unsupported = test)]
fn hostile_cursors_have_no_position() {
    let mut room = engine(1);
    room.local_edit(&[edit(0, 0, "content")]).unwrap();
    let at = |client, clock| [vec![0], number(client), number(clock), vec![0]].concat();
    assert_eq!(room.cursor_position(&at(1, 3)), Some(3));
    let hostile = [
        at(1, 7),
        at(2, 0),
        at((1 << 53) + 1, 0),
        at(1, u32::MAX.into()),
        at(1, u64::MAX),
        [&[1], &string("other")[..], &[0]].concat(),
        [&[2], &number(1)[..], &number(0), &[0]].concat(),
        [at(1, 3), vec![0]].concat(),
    ];
    for cursor in hostile {
        assert_eq!(room.cursor_position(&cursor), None, "{cursor:?}");
    }
    let mut rng = fastrand::Rng::with_seed(6);
    for _ in 0..20_000 {
        let length = rng.usize(..12);
        let bytes: Vec<u8> = std::iter::repeat_with(|| rng.u8(..)).take(length).collect();
        assert!(room.cursor_position(&bytes).is_none_or(|p| p <= 7));
    }
}
