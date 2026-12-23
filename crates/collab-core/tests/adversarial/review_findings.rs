//! Attacks found by the independent review of the first version.

use collab_core::{ApplyError, CloseCode, EditError, Frame, SyncEngine, first_divergence};
use wasm_bindgen_test::wasm_bindgen_test;

use crate::common::{edit, engine};
use crate::wire::{block, number, send, text_block, update};

fn room() -> SyncEngine {
    let mut room = engine(1);
    room.local_edit(&[edit(0, 0, "content")]).unwrap();
    room
}

fn sync(to: &mut SyncEngine, from: &mut SyncEngine) {
    let state_vector = to.state_vector();
    let request = Frame::SyncRequest { state_vector }.encode();
    let reply = from.receive(&request).unwrap().reply.unwrap();
    to.receive(&reply).unwrap();
}

/// Held-back deletions used to hide real text from the size check.
#[wasm_bindgen_test(unsupported = test)]
fn held_back_blocks_cannot_hide_text_from_the_size_limit() {
    let mut room = engine(1);
    let text = "a".repeat(200_000);
    for client in 10..20 {
        let hidden = block(1, Some((77, 0)), None, &number(200_001));
        let _ = send(&mut room, update(client, 0, &[hidden], &[]));
        let _ = send(
            &mut room,
            update(client, 1, &[text_block(None, None, &text)], &[]),
        );
        let _ = send(
            &mut room,
            update(client, 0, &[text_block(None, None, &text)], &[]),
        );
    }
    assert!(room.text().len() <= 512 * 1024, "{}", room.text().len());
    let mut newcomer = engine(2);
    sync(&mut newcomer, &mut room);
    assert!(newcomer.text() == room.text());
}

/// yrs subtracts clocks as signed 32-bit numbers.
#[wasm_bindgen_test(unsupported = test)]
fn clocks_beyond_31_bits_are_refused() {
    let mut room = room();
    for clock in [1 << 31, (1 << 31) - 1, 3_000_000_000, u32::MAX as u64 - 1] {
        let bytes = update(9, clock, &[text_block(Some((1, 0)), None, "x")], &[]);
        assert_eq!(room.apply_update(&bytes), Err(ApplyError::InvalidUpdate));
    }
    room.apply_update(&update(9, 0, &[text_block(None, None, "y")], &[]))
        .unwrap();
    let mut newcomer = engine(2);
    sync(&mut newcomer, &mut room);
    assert_eq!(newcomer.text(), room.text());
}

/// A forged update can use up another client's operation numbers. That client
/// has to notice, instead of typing text that nobody else receives.
#[wasm_bindgen_test(unsupported = test)]
fn a_client_with_used_up_clocks_is_told() {
    let (mut victim, mut other) = (room(), engine(2));
    sync(&mut other, &mut victim);
    let forged = block(1, Some((1, 6)), None, &number((1 << 31) - 1 - 7));
    victim.apply_update(&update(1, 7, &[forged], &[])).unwrap();

    match victim.local_edit(&[edit(0, 0, "x")]) {
        Ok(update) => {
            other.apply_update(&update).unwrap();
            assert_eq!(other.text(), victim.text());
        }
        Err(error) => {
            assert_eq!(error, EditError::DocumentTooLarge);
            assert_eq!(victim.text(), "content");
        }
    }
    assert_eq!(victim.undo(), None);
    assert_eq!(victim.text(), "content");
}

/// yrs walks through gaps recursively, which overflowed the stack.
#[wasm_bindgen_test(unsupported = test)]
fn long_rows_of_gaps_do_not_overflow_the_stack() {
    let mut blocks = vec![text_block(Some((77, 0)), None, "x")];
    blocks.extend(std::iter::repeat_n(vec![10, 1], 200_000));
    blocks.push(text_block(None, None, "y"));
    let mut room = room();
    let result = room.apply_update(&update(9, 0, &blocks, &[]));
    assert_eq!(result, Err(ApplyError::InvalidUpdate));
    // Clients without any blocks took the same path.
    let empty_clients: Vec<u8> = (100..1_100)
        .flat_map(|client| [number(0), number(client), number(0)].concat())
        .collect();
    let bytes = [number(1_000), empty_clients, number(0)].concat();
    assert_eq!(room.apply_update(&bytes), Err(ApplyError::InvalidUpdate));
    sync(&mut engine(2), &mut room);
}

/// Blocks that wait for each other can never be applied.
#[wasm_bindgen_test(unsupported = test)]
fn circular_neighbours_are_refused() {
    let itself = update(9, 0, &[text_block(Some((9, 0)), None, "x")], &[]);
    let later = update(
        9,
        0,
        &[
            text_block(None, Some((9, 1)), "x"),
            text_block(None, None, "y"),
        ],
        &[],
    );
    let section = |client: u64, neighbour| {
        let block = text_block(Some((neighbour, 0)), None, "x");
        [number(1), number(client), number(0), block].concat()
    };
    let each_other = [number(2), section(8, 9), section(9, 8), number(0)].concat();
    for bytes in [itself, later, each_other] {
        let mut room = room();
        assert_eq!(room.apply_update(&bytes), Err(ApplyError::InvalidUpdate));
        assert_eq!(room.text(), "content");
    }
}

/// One deletion that waits forever must not make every later edit expensive. All
/// later edits used to count as waiting text, until the size limit seemed near.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_deletion_that_never_applies_does_not_slow_down_the_room() {
    let mut author = engine(1);
    let start = author
        .local_edit(&[edit(0, 0, &"a".repeat(500_000))])
        .unwrap();
    let edits: Vec<_> = (0..1_500)
        .map(|i| {
            author
                .local_edit(&[edit(i * 2, i * 2, "bbbbbbbbbb")])
                .unwrap()
        })
        .collect();
    let time = |attacked: bool| {
        let mut room = engine(2);
        room.apply_update(&start).unwrap();
        if attacked {
            room.apply_update(&update(9, 0, &[], &[(77, 0, 1)]))
                .unwrap();
        }
        let begin = std::time::Instant::now();
        for edit in &edits {
            room.apply_update(edit).unwrap();
        }
        begin.elapsed()
    };
    let (normal, attacked) = (time(false), time(true));
    assert!(attacked < normal * 6, "{normal:?} became {attacked:?}");
}

/// A copy must not show an edit that it would leave out of a sync reply.
#[wasm_bindgen_test(unsupported = test)]
fn a_copy_shares_everything_it_shows() {
    let mut a = engine(8);
    let base = a.local_edit(&[edit(0, 0, "ab")]).unwrap();
    let first = a.local_edit(&[edit(0, 0, "1")]).unwrap();
    let second = a.local_edit(&[edit(0, 0, "2")]).unwrap();
    let third = a.local_edit(&[edit(4, 4, "3")]).unwrap();

    let (mut b, mut c) = (engine(2), engine(3));
    for update in [&base, &first, &third] {
        b.apply_update(update).unwrap();
    }
    for update in [&base, &first] {
        c.apply_update(update).unwrap();
    }
    sync(&mut c, &mut b);
    assert_eq!(first_divergence(&[&b, &c]), None);

    // The missing edit arrives, and both catch up with the author.
    b.apply_update(&second).unwrap();
    assert_eq!(first_divergence(&[&a, &b]), None);
    sync(&mut c, &mut b);
    assert_eq!(first_divergence(&[&a, &c]), None);
}

/// The sender has to know that an edit was not applied, so that it is not
/// confirmed as saved.
#[wasm_bindgen_test(unsupported = test)]
fn an_update_that_waits_is_reported() {
    let mut author = engine(8);
    let first = author.local_edit(&[edit(0, 0, "1")]).unwrap();
    let second = author.local_edit(&[edit(1, 1, "2")]).unwrap();
    let mut room = engine(1);
    let received = send(&mut room, second.clone()).unwrap();
    assert!(received.waiting && received.edits.is_empty());
    for (update, shown) in [(first, edit(0, 0, "1")), (second, edit(1, 1, "2"))] {
        let received = send(&mut room, update).unwrap();
        assert!(!received.waiting);
        assert_eq!(received.edits, [shown]);
    }
}

/// A small frame can ask for a huge amount of placement work.
#[wasm_bindgen_test(unsupported = test)]
fn frames_with_too_many_blocks_or_clients_are_refused() {
    let refused = |update: Vec<u8>| {
        let mut room = room();
        let error = room
            .receive(&Frame::Update { seq: 1, update }.encode())
            .unwrap_err();
        assert_eq!(error.close_code(), CloseCode::DocumentTooLarge);
        assert_eq!(room.text(), "content");
    };
    let blocks = vec![text_block(None, Some((1, 0)), "x"); 10_001];
    refused(update(9, 0, &blocks, &[]));

    let clients: Vec<u8> = (100..1_101)
        .flat_map(|client| {
            let block = text_block(None, Some((1, 0)), "x");
            [number(1), number(client), number(0), block].concat()
        })
        .collect();
    refused([number(1_001), clients, number(0)].concat());
}

/// What a browser gets when it opens a large, much edited document.
#[wasm_bindgen_test(unsupported = test)]
fn a_browser_can_open_a_document_larger_than_one_client_frame() {
    use collab_core::Limits;
    use std::sync::Arc;
    let mut server = engine(1);
    let half = "a".repeat(400_000);
    server.local_edit(&[edit(0, 0, &half)]).unwrap();
    // Many separate one-character blocks make the state much larger than the text.
    let mut client = 1 << 52;
    while server
        .receive(
            &Frame::SyncRequest {
                state_vector: vec![0],
            }
            .encode(),
        )
        .unwrap()
        .reply
        .unwrap()
        .len()
        <= 1 << 20
    {
        let blocks: Vec<_> = (0..9_000)
            .map(|i| text_block(Some((1, i * 40)), Some((1, i * 40 + 1)), "z"))
            .collect();
        server
            .apply_update(&update(client, 0, &blocks, &[]))
            .unwrap();
        client += 1;
    }
    let mut browser = SyncEngine::with_limits(2, Arc::new(|| 0_u64), Limits::for_browser());
    sync(&mut browser, &mut server);
    assert!(browser.text() == server.text());
}

/// yrs shows text that continues a garbage block, but leaves it out when the
/// document is loaded again, so the size check did not see it either.
#[wasm_bindgen_test(unsupported = test)]
fn garbage_blocks_cannot_hide_text() {
    let mut room = room();
    let garbage = update(9, 0, &[vec![0, 1]], &[]);
    assert_eq!(room.apply_update(&garbage), Err(ApplyError::InvalidUpdate));
    room.apply_update(&update(9, 0, &[text_block(None, None, "xyz")], &[]))
        .unwrap();
    let mut newcomer = engine(2);
    sync(&mut newcomer, &mut room);
    assert_eq!(newcomer.text(), room.text());
}

/// Small deleted blocks split the text into pieces. The size check used to
/// measure a copy in which these pieces were joined again.
#[wasm_bindgen_test(unsupported = test)]
fn split_text_counts_towards_the_state_limit() {
    use collab_core::Limits;
    use std::sync::Arc;
    const LIMIT: usize = 32_768;
    let limits = Limits {
        max_state_bytes: LIMIT,
        ..Limits::default()
    };
    let mut room = SyncEngine::with_limits(1, Arc::new(|| 0_u64), limits);
    room.local_edit(&[edit(0, 0, &"a".repeat(25_000))]).unwrap();
    for i in 0..2_000 {
        let blocks: Vec<_> = (0..10)
            .map(|k| block(1, Some((1, (i * 10 + k) * 2 % 24_999)), None, &[1]))
            .collect();
        if send(&mut room, update(9, u64::from(i) * 10, &blocks, &[])).is_err() {
            break;
        }
    }
    let state_vector = vec![0];
    let request = Frame::SyncRequest { state_vector }.encode();
    let state = room.receive(&request).unwrap().reply.unwrap();
    assert!(state.len() <= LIMIT + 5, "{} bytes", state.len());
}

/// After a refused update, the queue must not believe that it was applied.
#[wasm_bindgen_test(unsupported = test)]
fn a_refused_update_releases_nothing() {
    use collab_core::Limits;
    use std::sync::Arc;
    let limits = Limits {
        max_text_bytes: 100,
        ..Limits::default()
    };
    let mut room = SyncEngine::with_limits(1, Arc::new(|| 0_u64), limits);
    let waits_for_both = text_block(Some((9, 199)), Some((8, 0)), "w");
    let waits_for_both = update(7, 0, &[waits_for_both], &[]);
    assert!(send(&mut room, waits_for_both).unwrap().waiting);
    let too_large = update(9, 0, &[text_block(None, None, &"y".repeat(200))], &[]);
    assert_eq!(
        send(&mut room, too_large),
        Err(ApplyError::DocumentTooLarge.into())
    );
    let honest = update(8, 0, &[text_block(None, None, "ok")], &[]);
    let edits = send(&mut room, honest).unwrap().edits;
    assert_eq!(edits, [edit(0, 0, "ok")]);
}

/// Needs a reused client ID. The engine's own edits then close the gap.
#[wasm_bindgen_test(unsupported = test)]
fn updates_that_wait_for_local_edits_are_not_stuck() {
    let mut other = engine(9);
    let mut copy = engine(1);
    let early = update(9, 0, &[text_block(Some((1, 2)), None, "!")], &[]);
    copy.apply_update(&early).unwrap();
    copy.local_edit(&[edit(0, 0, "abc")]).unwrap();
    sync(&mut other, &mut copy);
    other.apply_update(&early).unwrap();
    sync(&mut copy, &mut other);
    assert_eq!((copy.text(), other.text()), ("abc!".into(), "abc!".into()));
}
