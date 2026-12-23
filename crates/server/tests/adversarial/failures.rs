use collab_core::Frame;

use crate::harness::{SECOND, User, World, converge, within};

#[tokio::test(flavor = "multi_thread")]
async fn r04_an_acknowledged_edit_does_not_depend_on_one_that_was_never_saved() {
    let world = World::new().await;
    let (mut a, mut b) = world.start_two().await;
    let mut owner = User::logged_in(&a, "owner").await;
    let room = owner.create_room(&a).await;
    let (on_a, on_b) = (owner.join(&a, &room).await, owner.join(&b, &room).await);

    // B gets this edit through Redis, but A cannot save it.
    a.postgres.cut();
    on_a.append("from a, ");
    on_b.shows(5 * SECOND, "from a, ").await;
    on_b.saved(on_b.append("from b")).await;
    a.crash().await;
    b.crash().await;

    let server = world.start().await;
    let newcomer = owner.join(&server, &room).await;
    assert_eq!(newcomer.text(), "from a, from b");
}

#[tokio::test(flavor = "multi_thread")]
async fn r04_another_instance_saves_what_a_crashed_one_could_not() {
    let world = World::new().await;
    let (mut a, mut b) = world.start_two().await;
    let mut owner = User::logged_in(&a, "owner").await;
    let room = owner.create_room(&a).await;
    let (on_a, on_b) = (owner.join(&a, &room).await, owner.join(&b, &room).await);
    a.postgres.cut();
    on_a.append("seen by others");
    on_b.shows(5 * SECOND, "seen by others").await;
    a.crash().await;
    // Everyone leaves, and nobody edits on B.
    drop((on_a, on_b));
    let rows = "SELECT count(*) FROM room_updates WHERE room_id = $1";
    let states = "SELECT count(*) FROM room_state WHERE room_id = $1";
    within(15 * SECOND, "B has saved it", async || {
        world.count(rows, &room).await + world.count(states, &room).await > 0
    })
    .await;
    b.crash().await;

    let server = world.start().await;
    let newcomer = owner.join(&server, &room).await;
    assert_eq!(newcomer.text(), "seen by others");
}

#[tokio::test(flavor = "multi_thread")]
async fn r04_a_long_postgres_failure_loses_nothing() {
    let world = World::new().await;
    let mut server = world.start().await;
    let mut owner = User::logged_in(&server, "owner").await;
    let room = owner.create_room(&server).await;
    let tab = owner.join(&server, &room).await;
    let mut last = 0;
    for round in 0..3 {
        server.postgres.cut();
        for i in 0..20 {
            last = tab.append(&format!("{round}.{i};"));
            tokio::time::sleep(SECOND / 10).await;
        }
        server.postgres.restore();
        tokio::time::sleep(SECOND / 2).await;
    }
    within(20 * SECOND, "all edits are saved", async || {
        tab.state().acked >= last
    })
    .await;
    let text = tab.text();
    server.crash().await;
    let server = world.start().await;
    assert_eq!(owner.join(&server, &room).await.text(), text);
}

#[tokio::test(flavor = "multi_thread")]
async fn r06_repair_brings_deletions_that_redis_lost() {
    let mut world = World::new().await;
    world.set("REPAIR_INTERVAL_SECONDS", "2");
    let (a, b) = world.start_two().await;
    let mut owner = User::logged_in(&a, "owner").await;
    let room = owner.create_room(&a).await;
    let (on_a, on_b) = (owner.join(&a, &room).await, owner.join(&b, &room).await);
    on_a.saved(on_a.append("keep delete keep")).await;
    on_b.shows(5 * SECOND, "delete").await;

    b.redis.cut();
    on_a.saved(on_a.edit(5, 12, "")).await;
    b.redis.restore();
    assert_eq!(converge(15 * SECOND, &[&on_a, &on_b]).await, "keep keep");
}

#[tokio::test(flavor = "multi_thread")]
async fn r10_an_update_that_was_committed_late_is_not_lost() {
    let world = World::new().await;
    let server = world.start().await;
    let mut owner = User::logged_in(&server, "owner").await;
    let room = owner.create_room(&server).await;
    let mut author = crate::common::engine(1);
    let first = author
        .local_edit(&[crate::common::edit(0, 0, "a")])
        .unwrap();
    let second = author
        .local_edit(&[crate::common::edit(1, 1, "b")])
        .unwrap();
    let insert = async |payload: &[u8]| {
        sqlx::query("INSERT INTO room_updates (room_id, payload) VALUES ($1, $2)")
            .bind(room.parse::<uuid::Uuid>().unwrap())
            .bind(payload)
            .execute(&world.db)
            .await
            .unwrap();
    };
    // The transaction with the first edit is still running somewhere.
    insert(&second).await;
    let tab = owner.join(&server, &room).await;
    assert_eq!(tab.text(), "");
    tab.saved(tab.append("own")).await;
    drop(tab);
    let count = "SELECT count(*) FROM room_updates WHERE room_id = $1";
    within(10 * SECOND, "the room is compacted", async || {
        world.count(count, &room).await == 1
    })
    .await;
    insert(&first).await;
    let text = owner.join(&server, &room).await.text();
    assert!(text == "abown" || text == "ownab", "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn r29_a_stuck_client_does_not_stop_the_shutdown() {
    let world = World::new().await;
    let mut server = world.start().await;
    let mut owner = User::logged_in(&server, "owner").await;
    let room = owner.create_room(&server).await;
    // Never reads and never answers.
    let _stuck = owner.open_socket(&server, &room).await.unwrap();
    let tab = owner.join(&server, &room).await;
    tab.append("last words");
    let witness = owner.join(&server, &room).await;
    witness.shows(5 * SECOND, "last words").await;
    server.signal("TERM").await;
    let status = server.exit_status(20 * SECOND).await;
    assert_eq!(status.code(), Some(0));
    let server = world.start().await;
    assert_eq!(owner.join(&server, &room).await.text(), "last words");
}

#[tokio::test(flavor = "multi_thread")]
async fn r29_the_server_waits_for_its_services_at_the_start() {
    let world = World::new().await;
    let server = world.launch().await;
    server.postgres.cut();
    server.redis.cut();
    tokio::time::sleep(2 * SECOND).await;
    assert!(!server.logs().contains("listening"));
    server.redis.restore();
    server.postgres.restore();
    within(20 * SECOND, "the server has started", async || {
        server.logs().contains("listening")
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn r38_two_instances_count_authors_together() {
    let world = World::new().await;
    let (a, b) = world.start_two().await;
    let mut owner = User::logged_in(&a, "owner").await;
    let room = owner.create_room(&a).await;
    let (on_a, on_b) = (owner.join(&a, &room).await, owner.join(&b, &room).await);
    // Both at the same moment, and only together too many.
    for (tab, first) in [(&on_a, 1_000), (&on_b, 5_000)] {
        let mut update = vec![0xd8, 0x04];
        for author in first..first + 600_u32 {
            let author = [author as u8 | 0x80, (author >> 7) as u8];
            update.extend([&[1], &author[..], &[0, 4, 1, 7], b"content", &[1, b'x']].concat());
        }
        update.push(0);
        tab.send(Frame::Update { seq: 9, update }.encode());
    }
    within(10 * SECOND, "one of them is closed", async || {
        !on_a.is_open() || !on_b.is_open()
    })
    .await;
    tokio::time::sleep(SECOND).await;
    let left = if on_a.is_open() { &on_a } else { &on_b };
    let closed = if on_a.is_open() { &on_b } else { &on_a };
    assert_eq!(closed.closed(SECOND).await, Some(4409));
    assert!(left.is_open(), "the other one was within the limit");
    let text = owner.join(&a, &room).await.text();
    assert_eq!(text, "x".repeat(600));
}
