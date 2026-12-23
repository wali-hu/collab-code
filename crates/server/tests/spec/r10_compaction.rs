use std::time::Duration;

use sqlx::Connection;
use uuid::Uuid;

use crate::common::{edit, engine};
use crate::harness::{SECOND, User, World, converge, within};

const UPDATES: &str = "SELECT count(*) FROM room_updates WHERE room_id = $1";
const STATES: &str = "SELECT count(*) FROM room_state WHERE room_id = $1";

#[tokio::test(flavor = "multi_thread")]
async fn r10_text_is_the_same_after_compactions_during_editing() {
    let mut world = World::new().await;
    world.set("COMPACT_AFTER_UPDATES", "5");
    let (mut a, mut b) = world.start_two().await;
    let mut owner = User::logged_in(&a, "owner").await;
    let room = owner.create_room(&a).await;
    let on_a = owner.join(&a, &room).await;
    let on_b = owner.join(&b, &room).await;
    let mut last = (0, 0);
    // Rows are written every 250 ms, so this gives about 40 per instance.
    for i in 0..200 {
        last = (on_a.append(&format!("a{i};")), on_b.edit(0, 0, "b"));
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    on_a.saved(last.0).await;
    on_b.saved(last.1).await;
    let text = converge(10 * SECOND, &[&on_a, &on_b]).await;
    assert_eq!(world.count(STATES, &room).await, 1);
    let rows = world.count(UPDATES, &room).await;
    assert!(rows < 20, "{rows} rows left");

    a.crash().await;
    b.crash().await;
    let server = world.start().await;
    assert_eq!(owner.join(&server, &room).await.text(), text);
}

#[tokio::test(flavor = "multi_thread")]
async fn r10_only_one_instance_compacts_a_room() {
    let world = World::new().await;
    let server = world.start().await;
    let mut owner = User::logged_in(&server, "owner").await;
    let room = owner.create_room(&server).await;

    // This test takes the place of the other instance.
    let mut other = world.db.acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(hashtextextended('compact:' || $1, 0))")
        .bind(&room)
        .execute(&mut *other)
        .await
        .unwrap();
    let tab = owner.join(&server, &room).await;
    tab.saved(tab.append("text")).await;
    drop(tab);
    tokio::time::sleep(3 * SECOND).await;
    assert_eq!(world.count(STATES, &room).await, 0);
    assert_eq!(world.count(UPDATES, &room).await, 1);
    // Closing the connection gives the lock back.
    other.detach().close().await.unwrap();

    let tab = owner.join(&server, &room).await;
    assert_eq!(tab.text(), "text");
    drop(tab);
    within(5 * SECOND, "the empty room is compacted", async || {
        world.count(STATES, &room).await == 1 && world.count(UPDATES, &room).await == 0
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn r10_a_row_that_was_not_read_is_not_deleted() {
    let world = World::new().await;
    let mut server = world.start().await;
    let mut owner = User::logged_in(&server, "owner").await;
    let room = owner.create_room(&server).await;

    // This row gets the lowest ID, but nobody can see it before the commit.
    let mut late = world.db.begin().await.unwrap();
    let update = engine(77).local_edit(&[edit(0, 0, "late")]).unwrap();
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO room_updates (room_id, payload) VALUES ($1, $2) RETURNING id",
    )
    .bind(room.parse::<Uuid>().unwrap())
    .bind(update)
    .fetch_one(&mut *late)
    .await
    .unwrap();

    let tab = owner.join(&server, &room).await;
    tab.saved(tab.append("early")).await;
    drop(tab);
    within(5 * SECOND, "the empty room is compacted", async || {
        world.count(STATES, &room).await == 1
    })
    .await;
    late.commit().await.unwrap();
    server.crash().await;

    let rows: Vec<i64> = sqlx::query_scalar("SELECT id FROM room_updates")
        .fetch_all(&world.db)
        .await
        .unwrap();
    assert_eq!(rows, [id]);
    let server = world.start().await;
    let text = owner.join(&server, &room).await.text();
    assert!(text == "lateearly" || text == "earlylate", "{text}");
}
