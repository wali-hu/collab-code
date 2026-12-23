use std::time::Instant;

use collab_core::Frame;

use crate::common::{edit, js_len};
use crate::harness::{SECOND, Server, User, World};

/// 5,000 characters by client 9 and `blocks` one-character blocks by client 8.
/// None of them has a left neighbour, so yrs compares each one with all others.
fn attack(first: u32, blocks: u32) -> Vec<u8> {
    let number = |mut value: u32| {
        let mut bytes = Vec::new();
        while value >= 0x80 {
            bytes.push(value as u8 | 0x80);
            value >>= 7;
        }
        bytes.push(value as u8);
        bytes
    };
    let mut update = number(1 + u32::from(first == 0));
    if first == 0 {
        update.extend([number(1), number(9), number(0)].concat());
        update.extend([&[4, 1, 7], &b"content"[..], &number(5_000)].concat());
        update.extend([b'a'; 5_000]);
    }
    update.extend([number(blocks), number(8), number(first)].concat());
    for i in first..first + blocks {
        update.extend([&[0x44, 9], &number(i)[..], &[1, b'x']].concat());
    }
    update.push(0);
    update
}

async fn room_with_guest(server: &Server) -> (User, User, String) {
    let mut owner = User::logged_in(server, "owner").await;
    let room = owner.create_room(server).await;
    let (edit_link, _) = owner.links(server, &room).await;
    let mut guest = User::stranger();
    guest.open_link(server, &edit_link).await;
    (owner, guest, room)
}

#[tokio::test(flavor = "multi_thread")]
async fn r36_heavy_honest_frames_are_accepted() {
    let world = World::new().await;
    let server = world.start().await;
    let (owner, _, room) = room_with_guest(&server).await;
    let tab = owner.join(&server, &room).await;
    let line = "let item = items[0];\n";
    tab.saved(tab.append(&line.repeat(500 * 1024 / line.len())))
        .await;

    let replacements: Vec<_> = (0..1_000)
        .map(|i| i * line.len() as u32)
        .map(|start| edit(start, start + 3, "var"))
        .collect();
    tab.saved(tab.edit_with(|_| replacements)).await;
    let tab = tab.disconnect().await;
    // One hour offline: 500 places with about 20 characters each.
    let mut rng = fastrand::Rng::with_seed(1);
    for _ in 0..500 {
        tab.edit(|text| {
            let at = rng.u32(..js_len(text));
            edit(at, at + 1, "twenty characters...")
        });
    }
    let tab = tab.connect(&owner, &server, &room).await.unwrap();
    tab.saved(1).await;
    let newcomer = owner.join(&server, &room).await;
    assert!(newcomer.text() == tab.text());
}

#[tokio::test(flavor = "multi_thread")]
async fn r36_a_slow_frame_closes_with_4429_even_after_reconnecting() {
    let world = World::new().await;
    let server = world.start().await;
    let (owner, guest, room) = room_with_guest(&server).await;
    let tab = owner.join(&server, &room).await;
    tab.saved(tab.append("original")).await;

    let update = attack(0, 5_000);
    assert!(update.len() < 42_000);
    // The second time, no budget is left.
    for limit in [2 * SECOND, SECOND] {
        let attacker = guest.join(&server, &room).await;
        let update = update.clone();
        attacker.send(Frame::Update { seq: 9, update }.encode());
        assert_eq!(attacker.closed(limit).await, Some(4429));
    }
    // Others in the room go on as before.
    let other = owner.join(&server, &room).await;
    assert_eq!(other.text(), "original");
    tab.append(" and more");
    other.shows(SECOND, "original and more").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn r36_frames_that_are_slow_together_close_with_4429() {
    let world = World::new().await;
    let server = world.start().await;
    let (_, guest, room) = room_with_guest(&server).await;
    let attacker = guest.join(&server, &room).await;
    for part in 0..50 {
        let update = attack(part * 100, 100);
        attacker.send(Frame::Update { seq: 9, update }.encode());
        tokio::time::sleep(SECOND / 40).await;
    }
    assert_eq!(attacker.closed(10 * SECOND).await, Some(4429));
}

#[tokio::test(flavor = "multi_thread")]
async fn r36_other_rooms_stay_fast_during_an_attack() {
    let world = World::new().await;
    let server = world.start().await;
    let (mut owner, _, attacked) = room_with_guest(&server).await;
    let (edit_link, _) = owner.links(&server, &attacked).await;
    let room = owner.create_room(&server).await;
    let (author, reader) = (
        owner.join(&server, &room).await,
        owner.join(&server, &room).await,
    );

    let frame = |_| {
        Frame::Update {
            seq: 9,
            update: attack(0, 5_000),
        }
        .encode()
    };
    let frames: Vec<_> = (0..8).map(frame).collect();
    // Eight attackers with a full budget each, more than this machine has cores.
    let mut attackers = Vec::new();
    for _ in &frames {
        let mut attacker = User::stranger();
        attacker.open_link(&server, &edit_link).await;
        attackers.push(attacker.join(&server, &attacked).await);
    }
    for (attacker, frame) in attackers.iter().zip(frames) {
        attacker.send(frame);
    }
    let start = Instant::now();
    for i in 0.. {
        author.append(&format!("{i};"));
        reader.shows(SECOND, &format!("{i};")).await;
        tokio::time::sleep(SECOND / 10).await;
        if start.elapsed() > 5 * SECOND {
            break;
        }
    }
    for attacker in &attackers {
        assert_eq!(attacker.closed(15 * SECOND).await, Some(4429));
    }
}
