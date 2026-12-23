use collab_core::Frame;

use crate::common::{edit, engine};
use crate::harness::{SECOND, User, World};

const MAX_TEXT: usize = 512 * 1024;

#[tokio::test(flavor = "multi_thread")]
async fn r09_text_of_exactly_512_kib_is_accepted_and_one_byte_more_is_not() {
    let world = World::new().await;
    let server = world.start().await;
    let mut owner = User::logged_in(&server, "owner").await;
    let room = owner.create_room(&server).await;
    let tab = owner.join(&server, &room).await;
    tab.saved(tab.append(&"a".repeat(MAX_TEXT))).await;

    // The browser would refuse this edit, so it comes from another engine.
    let update = engine(5).local_edit(&[edit(0, 0, "b")]).unwrap();
    let other = owner.join(&server, &room).await;
    other.send(Frame::Update { seq: 9, update }.encode());
    assert_eq!(other.closed(5 * SECOND).await, Some(4409));

    let newcomer = owner.join(&server, &room).await;
    assert!(newcomer.text() == "a".repeat(MAX_TEXT));
    assert!(tab.is_open());
}

#[tokio::test(flavor = "multi_thread")]
async fn r09_a_frame_over_1_mib_closes_with_1009() {
    let world = World::new().await;
    let server = world.start().await;
    let mut owner = User::logged_in(&server, "owner").await;
    let room = owner.create_room(&server).await;
    let tab = owner.join(&server, &room).await;
    let mut frame = vec![0; 1024 * 1024 + 1];
    frame[0] = 0x03;
    tab.send(frame);
    assert_eq!(tab.closed(5 * SECOND).await, Some(1009));
    assert_eq!(owner.join(&server, &room).await.text(), "");
}

#[tokio::test(flavor = "multi_thread")]
async fn r09_the_151st_connection_is_refused_with_503() {
    let world = World::new().await;
    let server = world.start().await;
    let mut owner = User::logged_in(&server, "owner").await;
    let room = owner.create_room(&server).await;
    let mut tabs = Vec::new();
    for _ in 0..150 {
        tabs.push(owner.join(&server, &room).await);
    }
    assert_eq!(owner.open_socket(&server, &room).await.err(), Some(503));
    // Another room is not affected, and a free place can be used again.
    let other_room = owner.create_room(&server).await;
    owner.join(&server, &other_room).await;
    tabs.pop();
    crate::harness::within(5 * SECOND, "a place is free", async || {
        owner.open_socket(&server, &room).await.is_ok()
    })
    .await;
}
