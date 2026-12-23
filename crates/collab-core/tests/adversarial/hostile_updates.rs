use collab_core::{ApplyError, CloseCode, Frame, SyncEngine, first_divergence};
use wasm_bindgen_test::wasm_bindgen_test;

use crate::common::{apply_like_editor, edit, engine};
use crate::wire::{block, number, string, text_block, update};

const TOO_BIG_ID: u64 = 1 << 53;

fn room() -> SyncEngine {
    let mut room = engine(1);
    room.local_edit(&[edit(0, 0, "content")]).unwrap();
    room
}

fn assert_refused(name: &str, bytes: &[u8]) {
    let mut room = room();
    let before = (room.text(), room.state_vector());
    assert_eq!(
        room.apply_update(bytes),
        Err(ApplyError::InvalidUpdate),
        "{name}"
    );
    assert_eq!((room.text(), room.state_vector()), before, "{name}");
}

/// The hand-written encoder has to be right, or the other tests prove nothing.
#[wasm_bindgen_test(unsupported = test)]
fn hand_written_updates_are_understood() {
    let mut room = room();
    let bytes = update(9, 0, &[text_block(Some((1, 0)), Some((1, 1)), "😀")], &[]);
    room.apply_update(&bytes).unwrap();
    assert_eq!(room.text(), "c😀ontent");
    room.apply_update(&update(9, 0, &[], &[(1, 0, 1), (9, 0, 2)]))
        .unwrap();
    assert_eq!(room.text(), "ontent");
}

#[wasm_bindgen_test(unsupported = test)]
fn anything_other_than_plain_text_is_refused() {
    let kinds: [(&str, u8, Vec<u8>); 9] = [
        ("JSON", 2, [number(1), string("1")].concat()),
        ("binary", 3, vec![1, 0]),
        ("embed", 5, string("{}")),
        ("format", 6, [string("bold"), string("true")].concat()),
        ("shared array", 7, vec![0]),
        ("shared map", 7, vec![1]),
        ("any", 8, vec![1, 126]),
        ("sub-document", 9, [string("id"), vec![118, 0]].concat()),
        ("unknown", 11, vec![1]),
    ];
    for (name, kind, content) in kinds {
        let beside_text = block(kind, Some((1, 0)), None, &content);
        assert_refused(name, &update(9, 0, &[beside_text], &[]));
        let at_start = block(kind, None, None, &content);
        assert_refused(name, &update(9, 0, &[at_start], &[]));
    }
}

#[wasm_bindgen_test(unsupported = test)]
fn text_outside_the_document_is_refused() {
    let other_root = [&[4, 1], &string("other")[..], &string("x")].concat();
    assert_refused("another shared text", &update(9, 0, &[other_root], &[]));
    let inside_item = [&[4, 0, 1, 0], &string("x")[..]].concat();
    assert_refused("inside another item", &update(9, 0, &[inside_item], &[]));
    let map_entry = [
        &[0x24, 1],
        &string("content")[..],
        &string("key"),
        &string("x"),
    ]
    .concat();
    assert_refused("map entry", &update(9, 0, &[map_entry], &[]));
}

#[wasm_bindgen_test(unsupported = test)]
fn client_ids_over_53_bits_are_refused_everywhere() {
    let text = || text_block(None, None, "x");
    for id in [TOO_BIG_ID, TOO_BIG_ID + 1, u64::MAX] {
        assert_refused("author", &update(id, 0, &[text()], &[]));
        assert_refused("deleted text", &update(9, 0, &[], &[(id, 0, 1)]));
        for block in [
            text_block(Some((id, 0)), None, "x"),
            text_block(None, Some((id, 0)), "x"),
        ] {
            assert_refused("neighbour", &update(9, 0, &[block], &[]));
        }
        let state_vector = [number(1), number(id), number(0)].concat();
        let error = room()
            .receive(&Frame::SyncRequest { state_vector }.encode())
            .unwrap_err();
        assert_eq!(error.close_code(), CloseCode::Malformed);
    }
    // The largest allowed ID still works.
    let mut room = room();
    room.apply_update(&update(TOO_BIG_ID - 1, 0, &[text()], &[]))
        .unwrap();
    assert_eq!(room.text().len(), "contentx".len());
}

#[wasm_bindgen_test(unsupported = test)]
fn impossible_clocks_and_lengths_are_refused() {
    const MAX: u64 = u32::MAX as u64;
    let text = || text_block(None, None, "x");
    let deleted = |length| block(1, Some((1, 0)), None, &number(length));

    assert_refused("clock overflow", &update(9, MAX, &[text()], &[]));
    assert_refused("clock over 32 bits", &update(9, 1 << 35, &[text()], &[]));
    assert_refused("sum overflow", &update(9, 1, &[deleted(MAX)], &[]));
    assert_refused(
        "empty text",
        &update(9, 0, &[text_block(None, None, "")], &[]),
    );
    assert_refused("empty deleted block", &update(9, 0, &[deleted(0)], &[]));
    assert_refused("empty gap", &update(9, 0, &[vec![10, 0]], &[]));
    assert_refused("empty garbage", &update(9, 0, &[vec![0, 0]], &[]));
    assert_refused("empty range", &update(9, 0, &[], &[(1, 0, 0)]));
    assert_refused("range overflow", &update(9, 0, &[], &[(1, 2, MAX)]));
    assert_refused("client twice", &update(9, 0, &[], &[(1, 0, 1), (1, 3, 1)]));
    assert_refused("ranges out of order", &[0, 1, 1, 2, 4, 1, 0, 1]);
    assert_refused("overlapping ranges", &[0, 1, 1, 2, 0, 3, 2, 1]);
    assert_refused(
        "invalid UTF-8",
        &update(9, 0, &[vec![0x84, 1, 0, 1, 0xff]], &[]),
    );
    assert_refused("padded number", &[0x80, 0x00, 0]);
    assert_refused("trailing bytes", &[0, 0, 0]);
}

/// A few bytes that claim billions of entries must not cost time or memory.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn claimed_sizes_are_not_trusted() {
    let start = std::time::Instant::now();
    let huge = [0xff, 0xff, 0xff, 0xff, 0x0f];
    assert_refused("clients", &[&huge[..], &[0, 0, 0]].concat());
    assert_refused("blocks", &[&[1], &huge[..], &[9, 0, 0, 1]].concat());
    assert_refused("deleted clients", &[&[0], &huge[..], &[1]].concat());
    assert_refused("deleted ranges", &[&[0, 1, 1], &huge[..], &[1]].concat());
    assert_refused(
        "text length",
        &[&[1, 1, 9, 0, 0x84, 1, 0], &huge[..]].concat(),
    );
    let state_vector = [&huge[..], &[1]].concat();
    room()
        .receive(&Frame::SyncRequest { state_vector }.encode())
        .unwrap_err();
    assert!(start.elapsed().as_millis() < 500, "{:?}", start.elapsed());
}

/// A state vector may claim knowledge that nobody has.
#[wasm_bindgen_test(unsupported = test)]
fn state_vector_from_the_future_gets_an_answer() {
    let mut room = room();
    for clock in [3, 8, u32::MAX] {
        let state_vector = [number(1), number(1), number(clock.into())].concat();
        let request = Frame::SyncRequest { state_vector }.encode();
        assert!(room.receive(&request).unwrap().reply.is_some());
    }
    assert_eq!(room.text(), "content");
}

/// An honest client cannot split an emoji, but a modified one can. The emoji
/// is lost, as if it had been deleted, but all copies and editors still agree.
#[wasm_bindgen_test(unsupported = test)]
fn splitting_an_emoji_keeps_copies_and_editors_equal() {
    let middle = (Some((1, 1)), Some((1, 2)));
    let attacks: [(&str, Vec<u8>); 6] = [
        (
            "insert",
            update(9, 0, &[text_block(middle.0, middle.1, "X")], &[]),
        ),
        ("delete first half", update(9, 0, &[], &[(1, 1, 1)])),
        ("delete second half", update(9, 0, &[], &[(1, 2, 1)])),
        (
            "invisible block",
            update(9, 0, &[block(1, middle.0, middle.1, &[3])], &[]),
        ),
        (
            "garbage block",
            update(9, 0, &[block(1, middle.0, None, &[1])], &[]),
        ),
        (
            "insert and delete",
            update(9, 0, &[text_block(middle.0, None, "X")], &[(9, 0, 1)]),
        ),
    ];
    for (name, attack) in attacks {
        let mut author = engine(1);
        let start = author.local_edit(&[edit(0, 0, "a😀b")]).unwrap();
        let concurrent = author.local_edit(&[edit(3, 3, "!")]).unwrap();

        let orders = [
            [&start, &attack, &concurrent],
            [&start, &concurrent, &attack],
            [&attack, &concurrent, &start],
        ];
        let mut copies = Vec::new();
        for (i, order) in orders.into_iter().enumerate() {
            let mut copy = engine(20 + i as u64);
            let mut editor = String::new();
            for update in order {
                let edits = copy.apply_update(update).unwrap();
                editor = apply_like_editor(&editor, &edits);
            }
            assert_eq!(editor, copy.text(), "{name}, order {i}");
            // The copy is still usable, at every position it shows.
            copy.local_edit(&[edit(1, 1, "ok")]).unwrap();
            copy.undo().unwrap();
            assert_eq!(copy.text(), editor, "{name}, order {i}");
            copies.push(copy);
        }
        assert_eq!(
            first_divergence(&copies.iter().collect::<Vec<_>>()),
            None,
            "{name}"
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod properties {
    use proptest::prelude::*;

    use collab_core::{ReceiveError, TextEdit};

    use crate::common::js_len;
    use crate::wire::send;

    use super::*;

    const TEXTS: [&str; 5] = ["a", "xyz", "😀", "😀😎", "é\r\n"];

    #[derive(Debug, Clone)]
    struct Attack {
        client: u64,
        clock: u32,
        blocks: Vec<(Vec<u8>, u32)>,
        deletes: Vec<(u64, u64, u64)>,
    }

    impl Attack {
        fn encode(&self, clock: u32) -> Vec<u8> {
            let blocks: Vec<_> = self.blocks.iter().map(|(bytes, _)| bytes.clone()).collect();
            update(self.client, clock.into(), &blocks, &self.deletes)
        }
    }

    /// Well-formed blocks with arbitrary neighbours: existing text, the block
    /// itself, blocks that never arrive, the wrong way around.
    ///
    /// `authors` and `length` say whose text the attack may refer to. If
    /// `adjacent`, the neighbours are next to each other in client 1's text, as
    /// they always are for an honest client.
    fn attack(
        authors: &'static [u64],
        length: u32,
        adjacent: bool,
    ) -> impl Strategy<Value = Attack> {
        let ids = move || prop::sample::select(authors);
        let neighbour = move || prop::option::of((ids(), 0..length));
        let one_block =
            (neighbour(), neighbour(), 0_usize..6).prop_map(move |(left, right, kind)| {
                let right = match left {
                    _ if !adjacent => right,
                    None => Some((1, 0)),
                    Some((client, clock)) => Some((client, clock + 1)).filter(|r| r.1 < length),
                };
                match kind {
                    5 => (block(1, left, right, &[2]), 2),
                    text => {
                        let length = TEXTS[text].encode_utf16().count() as u32;
                        (text_block(left, right, TEXTS[text]), length)
                    }
                }
            });
        let deletes = prop::collection::btree_map(ids(), (0_u64..6, 1_u64..4), 0..3);
        (
            prop::sample::select(vec![8_u64, 9]),
            0_u32..6,
            prop::collection::vec(one_block, 0..5),
            deletes,
        )
            .prop_map(|(client, clock, blocks, deletes)| Attack {
                client,
                clock,
                blocks,
                deletes: deletes.into_iter().map(|(c, (s, l))| (c, s, l)).collect(),
            })
    }

    fn many_authors() -> impl Strategy<Value = Vec<u8>> {
        const LIMIT: u32 = i32::MAX as u32;
        let clock = prop_oneof![
            8 => 0_u32..6,
            1 => LIMIT - 3..LIMIT + 3,
            1 => u32::MAX - 3..u32::MAX,
        ];
        let blocks = prop_oneof![
            9 => attack(&[1, 2, 7, 8, 9], 14, false).prop_map(|attack| attack.blocks),
            1 => Just(vec![(vec![10, 2], 2)]),
            1 => Just(vec![(vec![0, 1], 1)]),
            1 => Just(vec![(block(1, None, Some((1, 0)), &number(LIMIT.into())), LIMIT)]),
        ];
        let sections = prop::collection::btree_map(7_u64..10, (clock, blocks), 1..4);
        let deletes = prop::option::of((0_u64..10, 0_u64..9, 1_u64..4));
        (sections, deletes).prop_map(|(sections, delete)| {
            let count = number(sections.len() as u64);
            let sections = sections.into_iter().flat_map(|(client, (clock, blocks))| {
                let head = [blocks.len() as u64, client, clock.into()].map(number);
                let blocks = blocks.into_iter().flat_map(|(bytes, _)| bytes);
                head.concat().into_iter().chain(blocks).collect::<Vec<_>>()
            });
            let deletes = update(0, 0, &[], delete.as_slice());
            [count, sections.collect(), deletes[1..].to_vec()].concat()
        })
    }

    /// The state vector as sorted `(client, clock)` pairs.
    fn clocks(copy: &SyncEngine) -> Vec<(u64, u64)> {
        let mut numbers = Vec::new();
        let (mut value, mut shift) = (0, 0);
        for byte in copy.state_vector() {
            value |= u64::from(byte & 0x7f) << shift;
            shift += 7;
            if byte < 0x80 {
                numbers.push(value);
                (value, shift) = (0, 0);
            }
        }
        let mut pairs: Vec<_> = numbers[1..].chunks(2).map(|p| (p[0], p[1])).collect();
        pairs.sort_unstable();
        pairs
    }

    /// Mixes attacks with honest edits and checks the room after every step.
    fn run(attacks: Vec<Vec<u8>>) -> Result<SyncEngine, TestCaseError> {
        // The same as client frames, which take another way into the document.
        run_with(attacks.clone(), |room, update| {
            send(room, update).map(|received| received.edits)
        })?;
        run_with(attacks, |room, update| Ok(room.apply_update(&update)?))
    }

    fn run_with(
        attacks: Vec<Vec<u8>>,
        apply: fn(&mut SyncEngine, Vec<u8>) -> Result<Vec<TextEdit>, ReceiveError>,
    ) -> Result<SyncEngine, TestCaseError> {
        let (mut room, mut honest) = (engine(1), engine(2));
        let start = room.local_edit(&[edit(0, 0, "ab😀cd😎e")]).unwrap();
        let mut editor = room.text();
        honest.apply_update(&start).unwrap();
        for attack in attacks {
            let honest_edit = honest.local_edit(&[edit(0, 0, "h")]).unwrap();
            for update in [attack, honest_edit] {
                let before = room.state_vector();
                match apply(&mut room, update) {
                    Ok(edits) => editor = apply_like_editor(&editor, &edits),
                    Err(error) => {
                        prop_assert_eq!(error, ApplyError::InvalidUpdate.into());
                        prop_assert_eq!(&before, &room.state_vector());
                    }
                }
                prop_assert_eq!(&editor, &room.text());
            }
        }
        Ok(room)
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(4_000))]

        /// Includes different content under the same operation ID. Copies may
        /// then disagree (an accepted risk, section 7), but nothing may crash
        /// and every editor has to show what its own copy contains.
        #[test]
        fn hostile_updates_never_break_a_room(
            attacks in prop::collection::vec(attack(&[1, 2, 8, 9, 77], 14, false), 1..8),
        ) {
            let mut room = run(attacks.iter().map(|a| a.encode(a.clock)).collect())?;
            room.local_edit(&[edit(0, 0, "still works")]).unwrap();
        }

        /// Several authors per update, blocks that wait for each other, gaps and
        /// clocks next to the limits. Whatever a room accepts, it also shares.
        #[test]
        fn a_room_shares_everything_it_accepts(
            updates in prop::collection::vec(many_authors(), 1..10),
        ) {
            let mut room = run(updates)?;
            let request = Frame::SyncRequest { state_vector: vec![0] }.encode();
            let reply = room.receive(&request).unwrap().reply.unwrap();
            let mut newcomer = engine(3);
            prop_assert!(!newcomer.receive(&reply).unwrap().waiting);
            prop_assert_eq!(clocks(&newcomer), clocks(&room));
            // The order may differ (section 7), but no text may be missing.
            prop_assert_eq!(js_len(&newcomer.text()), js_len(&room.text()));
        }

        /// With new operation IDs and neighbours that are next to each other,
        /// everyone also sees the same text, even if emoji are split. Otherwise
        /// a modified client can make copies disagree (accepted, section 7).
        #[test]
        fn newcomers_agree_after_hostile_updates(
            // Client 1 wrote the nine units of the first text.
            attacks in prop::collection::vec(attack(&[1], 9, true), 1..8),
        ) {
            let mut clocks = std::collections::HashMap::new();
            let updates = attacks
                .iter()
                .map(|attack| {
                    let clock = clocks.entry(attack.client).or_insert(0);
                    let update = attack.encode(*clock);
                    *clock += attack.blocks.iter().map(|(_, length)| length).sum::<u32>();
                    update
                })
                .collect();
            let mut room = run(updates)?;
            let request = Frame::SyncRequest { state_vector: vec![0] }.encode();
            let reply = room.receive(&request).unwrap().reply.unwrap();
            let mut newcomer = engine(3);
            newcomer.receive(&reply).unwrap();
            prop_assert_eq!(newcomer.text(), room.text());
        }
    }
}
