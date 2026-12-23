use collab_core::Frame;
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::frame::Frame as RawFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::{Data, OpCode};

use crate::harness::{SECOND, User, World, within};

#[tokio::test(flavor = "multi_thread")]
async fn r09_a_seat_is_free_again_after_someone_leaves() {
    let world = World::new().await;
    let server = world.start().await;
    let mut owner = User::logged_in(&server, "owner").await;
    let room = owner.create_room(&server).await;
    let mut tabs = Vec::new();
    for _ in 0..150 {
        tabs.push(owner.join(&server, &room).await);
    }
    assert_eq!(owner.open_socket(&server, &room).await.err(), Some(503));
    tabs.pop();
    within(10 * SECOND, "someone else can come in", async || {
        owner.open_socket(&server, &room).await.is_ok()
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn r09_a_frame_far_above_the_limit_closes_with_1009() {
    let world = World::new().await;
    let server = world.start().await;
    let mut owner = User::logged_in(&server, "owner").await;
    let room = owner.create_room(&server).await;
    let other = owner.join(&server, &room).await;

    let whole = Message::binary(vec![3; 3 * 1024 * 1024]);
    let part =
        |code, is_last| Message::Frame(RawFrame::message(vec![3; 900 * 1024], code, is_last));
    let first = OpCode::Data(Data::Binary);
    let more = OpCode::Data(Data::Continue);
    let parts = vec![
        part(first, false),
        part(more, false),
        part(more, false),
        part(more, true),
    ];
    for messages in [vec![whole], parts] {
        let (mut sink, mut stream) = owner.open_socket(&server, &room).await.unwrap().split();
        // The server can close the connection before everything is sent.
        let send = tokio::spawn(async move {
            for message in messages {
                let _ = sink.send(message).await;
            }
            sink
        });
        let mut code = None;
        while let Some(Ok(message)) = stream.next().await {
            if let Message::Close(frame) = message {
                code = frame.map(|frame| u16::from(frame.code));
                break;
            }
        }
        assert_eq!(code, Some(1009));
        send.abort();
    }
    other.saved(other.append("still works")).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn r28_a_flood_of_messages_does_not_fill_the_memory() {
    let world = World::new().await;
    let server = world.start().await;
    let mut owner = User::logged_in(&server, "owner").await;
    let room = owner.create_room(&server).await;
    let other = owner.join(&server, &room).await;
    let before = server.memory_kib();
    let mut flood = Vec::new();
    for _ in 0..4 {
        let (mut sink, stream) = owner.open_socket(&server, &room).await.unwrap().split();
        flood.push(tokio::spawn(async move {
            let cursor = r#"{"t":"cursor","anchor":"AA==","head":"AA=="}"#;
            let _unread = stream;
            while sink.send(Message::text(cursor)).await.is_ok() {}
        }));
    }
    let mut most = 0;
    for i in 0..50 {
        other.append(&format!("{i};"));
        tokio::time::sleep(SECOND / 10).await;
        most = most.max(server.memory_kib().saturating_sub(before));
    }
    for task in flood {
        task.abort();
    }
    assert!(most < 100 * 1024, "{most} KiB more memory");
    other.saved(other.append("done")).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn r08_unexpected_messages_close_only_their_own_connection() {
    let world = World::new().await;
    let server = world.start().await;
    let mut owner = User::logged_in(&server, "owner").await;
    let room = owner.create_room(&server).await;
    let other = owner.join(&server, &room).await;
    let cursor = |text: String| format!(r#"{{"t":"cursor","anchor":"{text}","head":""}}"#);
    let bad = [
        Message::binary(Frame::Ack { seq: 1 }.encode()),
        Message::binary(Vec::new()),
        Message::text(cursor("x".repeat(300))),
        Message::text(" ".repeat(5_000)),
        Message::text("null"),
    ];
    for message in bad {
        let mut socket = owner.open_socket(&server, &room).await.unwrap();
        socket.send(message.clone()).await.unwrap();
        let mut code = None;
        while let Some(Ok(message)) = socket.next().await {
            if let Message::Close(frame) = message {
                code = frame.map(|frame| u16::from(frame.code));
            }
        }
        assert_eq!(code, Some(4400), "{message:?}");
    }
    assert!(other.is_open());
    other.saved(other.append("still works")).await;
}
