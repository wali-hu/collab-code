use collab_core::Frame;

use crate::harness::{SECOND, User, World};

/// One character each from `count` new authors.
fn authors(first: u64, count: u64) -> Vec<u8> {
    let number = |mut value: u64| {
        let mut bytes = Vec::new();
        while value >= 0x80 {
            bytes.push(value as u8 | 0x80);
            value >>= 7;
        }
        bytes.push(value as u8);
        bytes
    };
    let mut update = number(count);
    for author in first..first + count {
        update.extend([number(1), number(author), number(0)].concat());
        update.extend([&[4, 1, 7], &b"content"[..], &[1, b'x']].concat());
    }
    update.push(0);
    update
}

#[tokio::test(flavor = "multi_thread")]
async fn r38_a_session_can_add_a_limited_number_of_authors() {
    let world = World::new().await;
    let (a, b) = world.start_two().await;
    let mut owner = User::logged_in(&a, "owner").await;
    let room = owner.create_room(&a).await;
    let (edit_link, _) = owner.links(&a, &room).await;
    let mut guest = User::stranger();
    guest.open_link(&a, &edit_link).await;

    let tab = guest.join(&a, &room).await;
    let update = authors(1_000, 1_000);
    tab.send(Frame::Update { seq: 9, update }.encode());
    tab.saved(9).await;
    drop(tab);

    for server in [&a, &b] {
        let tab = guest.join(server, &room).await;
        let update = authors(5_000, 1);
        tab.send(Frame::Update { seq: 9, update }.encode());
        assert_eq!(tab.closed(5 * SECOND).await, Some(4409));
    }
    // Other sessions are not affected.
    let tab = owner.join(&b, &room).await;
    assert_eq!(tab.text(), "x".repeat(1_000));
    tab.saved(tab.append("!")).await;
}
