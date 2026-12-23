use crate::harness::{SECOND, Server, User, World, within};

async fn ready(server: &Server) -> u16 {
    User::stranger()
        .get(server, "/readyz")
        .await
        .status
        .as_u16()
}

#[tokio::test(flavor = "multi_thread")]
async fn r29_a_signal_saves_everything_and_tells_clients() {
    let world = World::new().await;
    let mut server = world.start().await;
    let mut owner = User::logged_in(&server, "owner").await;
    let room = owner.create_room(&server).await;
    let mut expected = String::new();
    for signal in ["TERM", "INT"] {
        let author = owner.join(&server, &room).await;
        let witness = owner.join(&server, &room).await;
        author.append(signal);
        expected.push_str(signal);
        // The server has accepted the edit, but perhaps not saved it yet.
        witness.shows(5 * SECOND, signal).await;
        server.signal(signal).await;

        assert_eq!(witness.closed(20 * SECOND).await, Some(1012), "{signal}");
        let restarting = |m: &serde_json::Value| m["t"] == "restarting";
        let message = witness.message(SECOND, "restarting", restarting).await;
        assert!(message["reconnect_after_ms"].is_u64(), "{message}");
        let status = server.exit_status(20 * SECOND).await;
        assert_eq!(status.code(), Some(0), "{signal}");

        server = world.start().await;
        assert_eq!(owner.join(&server, &room).await.text(), expected);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn r29_nothing_new_starts_during_shutdown() {
    let world = World::new().await;
    let mut server = world.start().await;
    let mut owner = User::logged_in(&server, "owner").await;
    let room = owner.create_room(&server).await;
    let tab = owner.join(&server, &room).await;
    tab.saved(tab.append("saved;")).await;
    assert_eq!(ready(&server).await, 200);

    // With an edit that cannot be saved, the shutdown takes a while.
    let witness = owner.join(&server, &room).await;
    server.postgres.cut();
    tab.append("not saved");
    witness.shows(5 * SECOND, "not saved").await;
    server.signal("TERM").await;
    within(5 * SECOND, "the shutdown has begun", async || {
        !witness.is_open()
    })
    .await;
    assert_eq!(ready(&server).await, 503);
    assert_eq!(owner.open_socket(&server, &room).await.err(), Some(503));

    // Someone who cannot wait sends the signal again.
    server.signal("TERM").await;
    let status = server.exit_status(2 * SECOND).await;
    assert!(status.code().is_some_and(|code| code != 0), "{status}");
}
