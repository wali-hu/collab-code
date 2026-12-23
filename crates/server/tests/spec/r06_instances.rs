use std::time::Duration;

use crate::harness::{SECOND, User, World, converge};

const COUNT_UPDATES: &str = "SELECT count(*) FROM room_updates WHERE room_id = $1";

#[tokio::test(flavor = "multi_thread")]
async fn r06_instances_catch_up_after_losing_redis() {
    let world = World::new().await;
    let (a, b) = world.start_two().await;
    let mut owner = User::logged_in(&a, "owner").await;
    let room = owner.create_room(&a).await;
    let on_a = owner.join(&a, &room).await;
    let on_b = owner.join(&b, &room).await;

    a.redis.cut();
    b.redis.cut();
    for i in 0..15 {
        on_a.append(&format!("a{i};"));
        on_b.append(&format!("b{i};"));
        tokio::time::sleep(SECOND).await;
    }
    assert!(!on_a.text().contains('b'), "Redis was not really cut");
    a.redis.restore();
    b.redis.restore();

    let text = converge(15 * SECOND, &[&on_a, &on_b]).await;
    for i in 0..15 {
        assert_eq!(text.matches(&format!("a{i};")).count(), 1, "{text}");
        assert_eq!(text.matches(&format!("b{i};")).count(), 1, "{text}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn r06_an_update_during_loading_is_not_lost() {
    let mut world = World::new().await;
    // Without the regular repair, which would hide the mistake.
    world.set("REPAIR_INTERVAL_SECONDS", "3600");
    let (a, b) = world.start_two().await;
    let mut owner = User::logged_in(&a, "owner").await;
    let room = owner.create_room(&a).await;
    let on_a = owner.join(&a, &room).await;
    on_a.saved(on_a.append("before;")).await;

    // Loading on B takes a few seconds, and A keeps typing all the time.
    b.postgres.delay(Duration::from_millis(400));
    let typing = async {
        for i in 0..100 {
            on_a.append(&format!("{i};"));
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let (on_b, ()) = tokio::join!(owner.join(&b, &room), typing);
    let text = converge(5 * SECOND, &[&on_a, &on_b]).await;
    assert!(text.ends_with("99;"), "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn r06_an_edit_is_sent_and_saved_only_once() {
    let mut world = World::new().await;
    world.set("REPAIR_INTERVAL_SECONDS", "3600");
    let (a, b) = world.start_two().await;
    let mut owner = User::logged_in(&a, "owner").await;
    let room = owner.create_room(&a).await;
    let author = owner.join(&a, &room).await;
    let others = [owner.join(&a, &room).await, owner.join(&b, &room).await];

    author.saved(author.append("once")).await;
    for other in &others {
        other.shows(5 * SECOND, "once").await;
    }
    // Enough time for an echo through Redis.
    tokio::time::sleep(2 * SECOND).await;
    for other in &others {
        assert_eq!(other.state().updates, 1);
        assert_eq!(other.text(), "once");
    }
    assert_eq!(world.count(COUNT_UPDATES, &room).await, 1);
}
