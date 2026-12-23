//! Problems found by the independent review of the second version.

use std::sync::Arc;

use collab_core::{
    CloseCode, EditError, Frame, Limits, ReceiveError, Received, SyncEngine, first_divergence,
};
use wasm_bindgen_test::wasm_bindgen_test;

use crate::common::{edit, engine};
use crate::wire::{number, send, text_block, update};

fn close_code(result: Result<Received, ReceiveError>) -> Option<CloseCode> {
    result.err().map(|error| error.close_code())
}

fn with_limits(client_id: u64, limits: Limits) -> SyncEngine {
    SyncEngine::with_limits(client_id, Arc::new(|| 0_u64), limits)
}

/// Every deleted range splits the text, which copies the rest of it.
#[wasm_bindgen_test(unsupported = test)]
fn frames_with_too_many_new_deletions_are_refused() {
    let mut room = engine(1);
    room.local_edit(&[edit(0, 0, &"a".repeat(100_000))])
        .unwrap();
    let deletions = |first: u64, count: u64| {
        let ranges = (0..count).flat_map(|i| {
            // Relative to nothing: every range has its own absolute clock.
            [number(2 * (first + i)), number(1)].concat()
        });
        let head = [number(0), number(1), number(1), number(count)].concat();
        head.into_iter().chain(ranges).collect::<Vec<u8>>()
    };
    let refused = send(&mut room, deletions(0, 10_001));
    assert_eq!(close_code(refused), Some(CloseCode::DocumentTooLarge));
    assert_eq!(room.text().len(), 100_000);

    for part in 0..3 {
        send(&mut room, deletions(part * 10_000, 10_000)).unwrap();
    }
    assert_eq!(room.text().len(), 70_000);
    // A sync reply lists all deletions again. Known ones cost nothing.
    let mut client = engine(2);
    let state_vector = vec![0];
    let request = Frame::SyncRequest { state_vector }.encode();
    let reply = room.receive(&request).unwrap().reply.unwrap();
    let Ok(Frame::SyncReply { update: all, .. }) = Frame::decode(&reply, usize::MAX) else {
        panic!("expected a sync reply");
    };
    client.apply_accepted(&all).unwrap();
    let state_vector = room.state_vector();
    let request = Frame::SyncRequest { state_vector }.encode();
    let reply = client.receive(&request).unwrap().reply.unwrap();
    let received = room.receive(&reply).unwrap();
    assert!(received.applied.is_empty() && received.edits.is_empty());
}

/// Loading a document takes yrs quadratic time in the number of authors whose
/// text builds on each other, and the state vector lists every author.
#[wasm_bindgen_test(unsupported = test)]
fn a_document_has_a_limited_number_of_authors() {
    let mut room = engine(1);
    let mut accepted = 0;
    let code = loop {
        let first = 100 + accepted;
        let sections = (first..first + 1_000).flat_map(|client| {
            let left = (client > 100).then(|| (client - 1, 0));
            [
                number(1),
                number(client),
                number(0),
                text_block(left, None, "x"),
            ]
            .concat()
        });
        let head = number(1_000).into_iter();
        let update = head.chain(sections).chain([0]).collect();
        match send(&mut room, update) {
            Ok(_) => accepted += 1_000,
            Err(error) => break error.close_code(),
        }
        assert!(accepted <= 10_000, "{accepted} authors");
    };
    assert_eq!(code, CloseCode::DocumentTooLarge);
    assert!(accepted >= 9_000, "refused after {accepted}");
    // Known authors can go on.
    let more = update(100, 1, &[text_block(Some((100, 0)), None, "y")], &[]);
    send(&mut room, more).unwrap();
}

/// Two servers can each accept an edit that is within the limit, before they
/// hear of each other. Both edits are saved, so both servers have to take them.
#[wasm_bindgen_test(unsupported = test)]
fn servers_never_refuse_what_another_server_has_accepted() {
    let (mut first, mut second) = (engine(1), engine(2));
    let write = |id, letter: &str| {
        engine(id)
            .local_edit(&[edit(0, 0, &letter.repeat(300 * 1024))])
            .unwrap()
    };
    let (a, b) = (write(3, "a"), write(4, "b"));
    send(&mut first, a.clone()).unwrap();
    send(&mut second, b.clone()).unwrap();
    first.apply_accepted(&b).unwrap();
    second.apply_accepted(&a).unwrap();
    let mut loaded = engine(5);
    let mut browser = with_limits(6, Limits::for_browser());
    for update in [&a, &b] {
        loaded.apply_accepted(update).unwrap();
        send(&mut browser, update.clone()).unwrap();
    }
    assert_eq!(
        first_divergence(&[&first, &second, &loaded, &browser]),
        None
    );
    assert_eq!(first.text().len(), 600 * 1024);

    // Now the document is over the limit. It can shrink, but not grow.
    let grow = browser.local_edit(&[edit(0, 0, "x")]);
    assert_eq!(grow, Err(EditError::DocumentTooLarge));
    let grow = update(9, 0, &[text_block(None, None, "x")], &[]);
    let refused = send(&mut first, grow);
    assert_eq!(close_code(refused), Some(CloseCode::DocumentTooLarge));
    let shrink = browser.local_edit(&[edit(0, 1_000, "")]).unwrap();
    send(&mut first, shrink).unwrap();
    assert_eq!(first.text().len(), 600 * 1024 - 1_000);
}

/// A client could leave expensive edits that only become work, and somebody
/// else's fault, when another user types the character they wait for.
#[wasm_bindgen_test(unsupported = test)]
fn a_client_cannot_leave_work_for_someone_else() {
    let (mut room, mut victim) = (engine(1), engine(2));
    let waits = update(9, 0, &[text_block(Some((2, 0)), None, "bomb")], &[]);
    let received = send(&mut room, waits.clone()).unwrap();
    assert!(received.waiting && received.applied.is_empty());
    // The server asks for what is missing instead of keeping the edit.
    let state_vector = room.state_vector();
    let request = Frame::SyncRequest { state_vector }.encode();
    assert_eq!(received.reply, Some(request));

    let typed = victim.local_edit(&[edit(0, 0, "v")]).unwrap();
    let received = send(&mut room, typed.clone()).unwrap();
    assert_eq!((received.applied, received.waiting), (vec![typed], false));
    assert_eq!(room.text(), "v");
    // Now that nothing is missing, it is an ordinary edit of its sender.
    send(&mut room, waits).unwrap();
    assert_eq!(room.text(), "vbomb");
}

/// The server saves and sends exactly what became part of the document.
#[wasm_bindgen_test(unsupported = test)]
fn the_result_lists_every_update_that_was_applied() {
    let mut author = engine(8);
    let [first, second, third] = ["1", "2", "3"].map(|text| {
        let end = author.text().len() as u32;
        author.local_edit(&[edit(end, end, text)]).unwrap()
    });
    let mut room = engine(1);
    for early in [&third, &second] {
        let received = room.apply_accepted(early).unwrap();
        assert!(received.waiting && received.applied.is_empty());
    }
    let received = room.apply_accepted(&first).unwrap();
    assert!(!received.waiting);
    assert_eq!(received.edits, [edit(0, 0, "123")]);
    let applied = received.applied;
    assert_eq!(applied.len(), 3);
    assert!(
        [&first, &second, &third]
            .iter()
            .all(|u| applied.contains(u))
    );
    // In this order they also work for a copy that starts from nothing.
    let mut copy = engine(2);
    for update in &applied {
        assert!(!copy.apply_accepted(update).unwrap().waiting);
    }
    // Nothing new: nothing to save.
    for update in [first, vec![0, 0]] {
        assert_eq!(send(&mut room, update), Ok(Received::default()));
    }
}

/// An edit from another server waits here, and a client sends what it needs.
#[wasm_bindgen_test(unsupported = test)]
fn a_client_frame_releases_accepted_updates_that_wait_for_it() {
    let mut author = engine(8);
    let first = author.local_edit(&[edit(0, 0, "1")]).unwrap();
    let second = author.local_edit(&[edit(1, 1, "2")]).unwrap();
    let mut room = engine(1);
    assert!(room.apply_accepted(&second).unwrap().waiting);
    let received = send(&mut room, first.clone()).unwrap();
    assert_eq!(received.edits, [edit(0, 0, "12")]);
    assert_eq!(received.applied, [first, second]);
}

#[wasm_bindgen_test(unsupported = test)]
fn limits_have_the_values_from_the_specification() {
    let limits = Limits::default();
    assert_eq!(limits.max_frame_bytes, 1024 * 1024);
    assert_eq!(limits.max_text_bytes, 512 * 1024);
    assert_eq!(limits.max_state_bytes, 2 * 1024 * 1024);
    assert_eq!(limits.max_authors, 10_000);
    // Exactly 10,000 blocks and 1,000 authors are fine.
    let blocks = vec![text_block(None, None, "x"); 10_000];
    send(&mut engine(1), update(9, 0, &blocks, &[])).unwrap();
}

/// The browser refuses an edit itself if the server would refuse it.
#[wasm_bindgen_test(unsupported = test)]
fn local_edits_and_undo_count_towards_the_state_limit() {
    let limits = Limits {
        max_state_bytes: 20_000,
        ..Limits::for_browser()
    };
    let mut client = with_limits(1, limits);
    client
        .local_edit(&[edit(0, 0, &"a".repeat(5_000))])
        .unwrap();
    let mut state_after = |use_undo: bool| {
        for i in 0..4_000 {
            let at = i * 2 % 5_000;
            if client.local_edit(&[edit(at, at + 1, "b")]).is_err() {
                break;
            }
            if use_undo {
                client.undo().unwrap();
            }
        }
        let state_vector = vec![0];
        let request = Frame::SyncRequest { state_vector }.encode();
        client.receive(&request).unwrap().reply.unwrap().len()
    };
    for use_undo in [true, false] {
        let size = state_after(use_undo);
        assert!((18_000..=20_200).contains(&size), "{size} bytes");
    }
}

#[wasm_bindgen_test(unsupported = test)]
fn edits_within_half_a_second_are_undone_together() {
    use std::sync::atomic::{AtomicU64, Ordering};
    let time = Arc::new(AtomicU64::new(1_000));
    let clock = Arc::clone(&time);
    let mut client = SyncEngine::new(1, Arc::new(move || clock.load(Ordering::Relaxed)));
    for (at, wait, text) in [(0, 0, "a"), (1, 100, "b"), (2, 2_000, "c")] {
        time.fetch_add(wait, Ordering::Relaxed);
        client.local_edit(&[edit(at, at, text)]).unwrap();
    }
    client.undo().unwrap();
    assert_eq!(client.text(), "ab");
    client.undo().unwrap();
    assert_eq!(client.text(), "");
}

fn state_of(room: &mut SyncEngine) -> Vec<u8> {
    let state_vector = vec![0];
    let request = Frame::SyncRequest { state_vector }.encode();
    room.receive(&request).unwrap().reply.unwrap()
}

/// Undoing a paste that was deleted again changes nothing. Afterwards there is
/// nothing left to undo or redo, but yrs still keeps the text.
#[wasm_bindgen_test(unsupported = test)]
fn text_kept_for_undo_is_left_out_even_when_nothing_can_be_undone() {
    // A clock that says 0 would turn off the grouping.
    let clock = Arc::new(|| 1_000_u64);
    let mut client = SyncEngine::with_limits(1, clock, Limits::for_browser());
    for _ in 0..5 {
        client
            .local_edit(&[edit(0, 0, &"a".repeat(500_000))])
            .unwrap();
        client.local_edit(&[edit(0, 500_000, "")]).unwrap();
        client.undo();
        assert_eq!(client.text(), "");
    }
    let state = state_of(&mut client);
    assert!(state.len() < 1_000, "{} bytes", state.len());
}

/// Redis and a repair can bring the same update twice while it waits.
#[wasm_bindgen_test(unsupported = test)]
fn an_update_that_waited_twice_is_listed_once() {
    let mut author = engine(8);
    let first = author.local_edit(&[edit(0, 0, "1")]).unwrap();
    let second = author.local_edit(&[edit(1, 1, "2")]).unwrap();
    let mut room = engine(1);
    room.apply_accepted(&second).unwrap();
    room.apply_accepted(&second).unwrap();
    let applied = room.apply_accepted(&first).unwrap().applied;
    assert_eq!(applied, [first, second]);
}

/// Two servers can bring a document over the state limit too. Deleting text
/// makes the state smaller, so it has to stay possible.
#[wasm_bindgen_test(unsupported = test)]
fn a_document_over_the_state_limit_can_shrink() {
    let small = |id, limits| {
        let limits = Limits {
            max_state_bytes: 3_000,
            ..limits
        };
        with_limits(id, limits)
    };
    let mut room = small(1, Limits::default());
    let mut browser = small(2, Limits::for_browser());
    for id in [3, 4] {
        let update = engine(id)
            .local_edit(&[edit(0, 0, &"a".repeat(2_000))])
            .unwrap();
        room.apply_accepted(&update).unwrap();
        browser.apply_accepted(&update).unwrap();
    }
    let grow = browser.local_edit(&[edit(0, 0, "x")]);
    assert_eq!(grow, Err(EditError::DocumentTooLarge));
    let grow = update(9, 0, &[text_block(None, None, "x")], &[]);
    let refused = close_code(send(&mut room, grow));
    assert_eq!(refused, Some(CloseCode::DocumentTooLarge));

    let shrink = browser.local_edit(&[edit(100, 4_000, "")]).unwrap();
    send(&mut room, shrink).unwrap();
    assert_eq!(room.text().len(), 100);
    // Now it is within the limit again.
    let grow = browser.local_edit(&[edit(0, 0, "x")]).unwrap();
    send(&mut room, grow).unwrap();
    assert!(state_of(&mut room).len() <= 3_000);
}

/// The quick estimate is far too high for an edit with many small changes.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn an_edit_is_refused_only_if_it_really_does_not_fit() {
    let mut client = engine(1);
    client
        .local_edit(&[edit(0, 0, &"ab".repeat(250_000))])
        .unwrap();
    let edits: Vec<_> = (0..10_000).map(|i| edit(i * 50, i * 50 + 1, "")).collect();
    client.local_edit(&edits).unwrap();
    assert_eq!(client.text().len(), 490_000);
}
