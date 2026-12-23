//! R36: a frame that needs too much time is given up.

use std::sync::Arc;
use std::time::Instant;

use collab_core::{CloseCode, Frame, ReceiveError, SyncEngine};

use crate::common::{edit, engine};

fn timed_engine() -> SyncEngine {
    let start = Instant::now();
    SyncEngine::new(1, Arc::new(move || start.elapsed().as_millis() as u64))
}

fn number(mut value: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    while value >= 0x80 {
        bytes.push(value as u8 | 0x80);
        value >>= 7;
    }
    bytes.push(value as u8);
    bytes
}

/// 5,000 characters by client 9, and before them 5,000 blocks by client 8 that
/// have no left neighbour. yrs compares each of them with all others.
fn attack() -> Vec<u8> {
    let mut update = [
        vec![2, 1, 9, 0, 4, 1, 7],
        b"content".to_vec(),
        number(5_000),
    ]
    .concat();
    update.extend([b'a'; 5_000]);
    update.extend([number(5_000), vec![8, 0]].concat());
    for i in 0..5_000 {
        update.extend([vec![0x44, 9], number(i), vec![1, b'x']].concat());
    }
    update.push(0);
    Frame::Update { seq: 1, update }.encode()
}

#[test]
fn r36_a_slow_frame_is_given_up_without_any_change() {
    let mut room = timed_engine();
    room.local_edit(&[edit(0, 0, "content")]).unwrap();
    let before = room.state_vector();

    let frame = attack();
    assert!(frame.len() < 42_000);
    let start = Instant::now();
    let error = room.receive_within(&frame, 200).unwrap_err();
    let time = start.elapsed().as_millis();
    assert_eq!(error, ReceiveError::OutOfTime);
    assert_eq!(error.close_code(), CloseCode::TooMuchWork);
    assert!(time < 1_000, "gave up only after {time} ms");
    assert_eq!(
        (room.text().as_str(), room.state_vector()),
        ("content", before)
    );

    // The room still works, and later edits are not affected.
    let update = engine(5).local_edit(&[edit(0, 0, "x")]).unwrap();
    let frame = Frame::Update { seq: 1, update }.encode();
    let received = room.receive_within(&frame, 200).unwrap();
    assert_eq!(received.edits.len(), 1);
}

#[test]
fn r36_honest_heavy_frames_fit_into_the_budget() {
    let (mut client, mut room) = (engine(2), timed_engine());
    let line = "let item = items[0];\n";
    let lines = 500 * 1024 / line.len();
    let paste = client
        .local_edit(&[edit(0, 0, &line.repeat(lines))])
        .unwrap();
    let replacements: Vec<_> = (0..1_000)
        .map(|i| i * line.len() as u32)
        .map(|start| edit(start, start + 3, "var"))
        .collect();
    let replace = client.local_edit(&replacements).unwrap();
    for update in [paste, replace] {
        let frame = Frame::Update { seq: 1, update }.encode();
        let received = room.receive_within(&frame, 1_000).unwrap();
        assert!(!received.waiting && !received.edits.is_empty());
    }
    assert!(room.text() == client.text());
}
