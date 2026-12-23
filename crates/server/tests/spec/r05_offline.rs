use std::sync::Arc;

use collab_core::{Frame, SyncEngine};
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message;

use crate::common::edit;
use crate::harness::{SECOND, Socket, User, World, converge};

#[tokio::test(flavor = "multi_thread")]
async fn r05_edits_from_both_sides_of_a_disconnect_survive() {
    let world = World::new().await;
    let server = world.start().await;
    let mut owner = User::logged_in(&server, "owner").await;
    let room = owner.create_room(&server).await;
    let first = owner.join(&server, &room).await;
    first.saved(first.append("start;")).await;
    let second = owner.join(&server, &room).await;

    let (first, second) = (first.disconnect().await, second.disconnect().await);
    for i in 0..30 {
        first.append(&format!("a{i};"));
        second.append(&format!("b{i};"));
        tokio::time::sleep(SECOND).await;
    }
    let first = first.connect(&owner, &server, &room).await.unwrap();
    let second = second.connect(&owner, &server, &room).await.unwrap();
    first.saved(1).await;
    second.saved(1).await;

    let newcomer = owner.join(&server, &room).await;
    let text = converge(5 * SECOND, &[&first, &second, &newcomer]).await;
    assert!(text.starts_with("start;"));
    for i in 0..30 {
        assert_eq!(text.matches(&format!("a{i};")).count(), 1, "{text}");
        assert_eq!(text.matches(&format!("b{i};")).count(), 1, "{text}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn r05_offline_edits_without_access_are_refused() {
    let world = World::new().await;
    let server = world.start().await;
    let mut owner = User::logged_in(&server, "owner").await;
    let room = owner.create_room(&server).await;
    let (edit_link, _) = owner.links(&server, &room).await;
    let mut guest = User::stranger();
    guest.open_link(&server, &edit_link).await;
    let tab = guest.join(&server, &room).await.disconnect().await;
    tab.append("too late");

    owner.reset_links(&server, &room).await;
    assert_eq!(tab.connect(&guest, &server, &room).await.err(), Some(404));
    assert_eq!(owner.join(&server, &room).await.text(), "");
}

/// All sync frames that arrive until the server has been silent for a second.
async fn frames(socket: &mut Socket) -> Vec<Frame> {
    let mut frames = Vec::new();
    while let Ok(message) = tokio::time::timeout(SECOND, socket.next()).await {
        if let Message::Binary(bytes) = message.unwrap().unwrap() {
            frames.push(Frame::decode(&bytes, usize::MAX).unwrap());
        }
    }
    frames
}

#[tokio::test(flavor = "multi_thread")]
async fn r05_an_edit_after_a_lost_one_is_not_confirmed_until_both_are_there() {
    let world = World::new().await;
    let server = world.start().await;
    let mut owner = User::logged_in(&server, "owner").await;
    let room = owner.create_room(&server).await;
    let mut socket = owner.open_socket(&server, &room).await.unwrap();
    let mut engine = SyncEngine::new(7, Arc::new(|| 0_u64));

    let _lost = engine.local_edit(&[edit(0, 0, "lost")]).unwrap();
    let update = engine.local_edit(&[edit(4, 4, " found")]).unwrap();
    let frame = Frame::Update { seq: 1, update }.encode();
    socket.send(Message::binary(frame)).await.unwrap();
    let answers = frames(&mut socket).await;
    assert!(!answers.iter().any(|f| matches!(f, Frame::Ack { .. })));
    let request = answers
        .into_iter()
        .rfind(|f| matches!(f, Frame::SyncRequest { .. }))
        .expect("the server asks for what is missing");

    let reply = engine.receive(&request.encode()).unwrap().reply.unwrap();
    let Ok(Frame::SyncReply { update, .. }) = Frame::decode(&reply, usize::MAX) else {
        panic!("expected a sync reply");
    };
    let frame = Frame::SyncReply { seq: 2, update }.encode();
    socket.send(Message::binary(frame)).await.unwrap();
    let answers = frames(&mut socket).await;
    assert!(answers.contains(&Frame::Ack { seq: 2 }), "{answers:?}");
    let newcomer = owner.join(&server, &room).await;
    assert_eq!(newcomer.text(), "lost found");
}
