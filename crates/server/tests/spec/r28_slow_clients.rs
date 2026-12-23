use std::time::Duration;

use collab_core::Frame;
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio_tungstenite::tungstenite::Message;

use crate::common::js_len;
use crate::harness::{SECOND, Socket, User, World};

/// Reads everything that is left and returns the close code.
async fn close_code(mut socket: Socket) -> Option<u16> {
    while let Some(Ok(message)) = socket.next().await {
        if let Message::Close(frame) = message {
            return frame.map(|f| f.code.into());
        }
    }
    None
}

/// Reads the first message, which tells a client its connection ID.
async fn connection_id(socket: &mut Socket) -> Value {
    let Some(Ok(Message::Text(text))) = socket.next().await else {
        panic!("expected a welcome message");
    };
    let mut welcome: Value = serde_json::from_str(&text).unwrap();
    welcome["conn_id"].take()
}

#[tokio::test(flavor = "multi_thread")]
async fn r28_slow_clients_are_closed_and_do_not_slow_down_others() {
    let world = World::new().await;
    let server = world.start().await;
    let mut owner = User::logged_in(&server, "owner").await;
    let room = owner.create_room(&server).await;
    let author = owner.join(&server, &room).await;
    let healthy = owner.join(&server, &room).await;

    let mut slow = owner.open_socket(&server, &room).await.unwrap();
    let mut stuck = owner.open_socket(&server, &room).await.unwrap();
    let slow_id = connection_id(&mut slow).await;
    for socket in [&mut slow, &mut stuck] {
        let state_vector = vec![0];
        let request = Frame::SyncRequest { state_vector }.encode();
        socket.send(Message::binary(request)).await.unwrap();
    }
    tokio::time::sleep(SECOND).await;
    let memory_before = server.memory_kib();

    // 40 MB in total, far more than the queue and all network buffers hold.
    let mut slowest = Duration::ZERO;
    let mut slow = Some(slow);
    let mut code = None;
    for i in 0..200 {
        let end = js_len(&author.text());
        author.edit(0, end, &format!("{i};").repeat(200_000 / 4));
        let marker = format!("marker {i}");
        author.append(&marker);
        slowest = slowest.max(healthy.shows(5 * SECOND, &marker).await);

        // The slow client reads again as soon as the server has given up on it.
        let is_gone = healthy.state().messages.iter().any(|m| {
            let removed = m["remove"].as_array();
            removed.is_some_and(|ids| ids.contains(&slow_id))
        });
        if is_gone && let Some(socket) = slow.take() {
            code = Some(tokio::spawn(close_code(socket)));
        }
    }
    assert!(slowest < SECOND, "an edit took {slowest:?}");
    let grown = server.memory_kib().saturating_sub(memory_before);
    assert!(grown < 100 * 1024, "{grown} KiB more memory");

    let code = code.expect("the server gives up on a client that does not read");
    let code = tokio::time::timeout(10 * SECOND, code).await.unwrap();
    assert_eq!(code.unwrap(), Some(4408));
    // The other client reads nothing at all, so no close message can reach it.
    // The server has to give up on it, and only what was on its way is left.
    let rest = async { while let Some(Ok(_)) = stuck.next().await {} };
    tokio::time::timeout(5 * SECOND, rest).await.unwrap();
    assert!(healthy.is_open() && author.is_open());
}
