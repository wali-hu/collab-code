use crate::harness::{SECOND, User, World, within};

#[tokio::test(flavor = "multi_thread")]
async fn r04_an_acknowledged_edit_survives_sigkill() {
    let world = World::new().await;
    let mut server = world.start().await;
    let mut owner = User::logged_in(&server, "owner").await;
    let room = owner.create_room(&server).await;
    let tab = owner.join(&server, &room).await;
    tab.saved(tab.append("kept")).await;
    server.crash().await;

    let server = world.start().await;
    assert_eq!(owner.join(&server, &room).await.text(), "kept");
}

#[tokio::test(flavor = "multi_thread")]
async fn r04_an_edit_lost_in_a_crash_is_sent_again_once() {
    let world = World::new().await;
    let mut server = world.start().await;
    let mut owner = User::logged_in(&server, "owner").await;
    let room = owner.create_room(&server).await;
    let tab = owner.join(&server, &room).await;
    tab.saved(tab.append("first ")).await;
    let other = owner.join(&server, &room).await;

    server.postgres.cut();
    let seq = tab.append("second");
    // The server has the edit, but cannot save it.
    other.shows(5 * SECOND, "second").await;
    assert!(tab.state().acked < seq);
    server.crash().await;
    drop(other);

    let server = world.start().await;
    assert_eq!(owner.join(&server, &room).await.text(), "first ");
    let tab = tab.disconnect().await;
    let tab = tab.connect(&owner, &server, &room).await.unwrap();
    // The first message on the new connection carries the missing edit.
    tab.saved(1).await;
    let newcomer = owner.join(&server, &room).await;
    assert_eq!(newcomer.text(), "first second");
    assert_eq!(tab.text(), "first second");
}

#[tokio::test(flavor = "multi_thread")]
async fn r04_nothing_is_acknowledged_without_postgres() {
    let world = World::new().await;
    let server = world.start().await;
    let mut owner = User::logged_in(&server, "owner").await;
    let room = owner.create_room(&server).await;
    let tab = owner.join(&server, &room).await;
    tab.saved(tab.append("a")).await;

    server.postgres.cut();
    let seq = tab.append("b");
    tokio::time::sleep(3 * SECOND).await;
    assert!(tab.state().acked < seq);

    // It is saved as soon as that is possible again.
    server.postgres.restore();
    within(20 * SECOND, "the edit is saved", async || {
        tab.state().acked >= seq
    })
    .await;
}
