use collab_core::Frame;
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message;

use crate::common::edit;
use crate::harness::{SECOND, Server, User, World};

/// Sends one message on a new connection and returns the close code.
async fn close_code_after(user: &User, server: &Server, room: &str, message: Message) -> u16 {
    let mut socket = user.open_socket(server, room).await.unwrap();
    socket.send(message).await.unwrap();
    let answer = async {
        while let Some(Ok(message)) = socket.next().await {
            if let Message::Close(Some(frame)) = message {
                return frame.code.into();
            }
        }
        panic!("closed without a code");
    };
    tokio::time::timeout(5 * SECOND, answer).await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn r08_malformed_messages_close_with_4400() {
    let world = World::new().await;
    let server = world.start().await;
    let mut owner = User::logged_in(&server, "owner").await;
    let room = owner.create_room(&server).await;
    let tab = owner.join(&server, &room).await;
    tab.saved(tab.append("unchanged")).await;

    let update = vec![0xff; 20];
    let invalid_update = Frame::Update { seq: 1, update }.encode();
    let messages = [
        ("empty", Message::binary(vec![])),
        ("unknown type", Message::binary(vec![0x7f, 0, 0])),
        ("truncated", Message::binary(vec![0x03, 1])),
        ("invalid update", Message::binary(invalid_update)),
        (
            "ack from a client",
            Message::binary(Frame::Ack { seq: 1 }.encode()),
        ),
        ("invalid JSON", Message::text("{")),
        ("unknown message", Message::text(r#"{"t":"welcome"}"#)),
    ];
    for (name, message) in messages {
        let code = close_code_after(&owner, &server, &room, message).await;
        assert_eq!(code, 4400, "{name}");
    }
    assert!(tab.is_open());
    assert_eq!(owner.join(&server, &room).await.text(), "unchanged");
}

#[tokio::test(flavor = "multi_thread")]
async fn r08_ten_thousand_random_frames_do_not_disturb_another_room() {
    const FRAMES: usize = 10_000;
    const ATTACKERS: usize = 8;
    let world = World::new().await;
    let server = world.start().await;
    let mut owner = User::logged_in(&server, "owner").await;
    let attacked = owner.create_room(&server).await;
    let healthy = owner.create_room(&server).await;
    let tab = owner.join(&server, &healthy).await;

    let mut engine = crate::common::engine(77);
    let update = engine.local_edit(&[edit(0, 0, "valid")]).unwrap();
    let valid = Frame::Update { seq: 1, update }.encode();
    let attack = async |seed: u64| {
        let mut rng = fastrand::Rng::with_seed(seed);
        let mut sent = 0;
        while sent < FRAMES / ATTACKERS {
            let mut socket = owner.open_socket(&server, &attacked).await.unwrap();
            // Goes on with the same connection until the server closes it.
            while sent < FRAMES / ATTACKERS {
                let frame = if rng.bool() {
                    let length = rng.usize(..64);
                    std::iter::repeat_with(|| rng.u8(..)).take(length).collect()
                } else {
                    let mut frame = valid.clone();
                    for _ in 0..rng.usize(1..4) {
                        let at = rng.usize(..frame.len());
                        frame[at] = rng.u8(..);
                    }
                    frame
                };
                sent += 1;
                if socket.send(Message::binary(frame)).await.is_err() {
                    break;
                }
            }
        }
    };
    let attacks = futures_util::future::join_all((0..ATTACKERS as u64).map(attack));
    let honest = async {
        for i in 0..20 {
            tab.saved(tab.append(&format!("{i};"))).await;
        }
    };
    tokio::join!(attacks, honest);
    assert!(tab.is_open());
    let newcomer = owner.join(&server, &healthy).await;
    assert_eq!(newcomer.text(), tab.text());
    assert!(tab.text().ends_with("19;"));
    // The attacked room can still be opened, too.
    let after = owner.join(&server, &attacked).await;
    after.saved(after.append("still works")).await;
}
