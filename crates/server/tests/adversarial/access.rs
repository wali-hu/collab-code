use serde_json::json;

use crate::harness::{SECOND, User, World};

#[tokio::test(flavor = "multi_thread")]
async fn r14_access_ends_even_if_redis_loses_the_message() {
    let world = World::new().await;
    let (a, b) = world.start_two().await;
    let mut owner = User::logged_in(&a, "owner").await;
    for delete in [false, true] {
        let room = owner.create_room(&a).await;
        let (edit_link, _) = owner.links(&a, &room).await;
        let mut guest = User::stranger();
        guest.open_link(&b, &edit_link).await;
        let tab = guest.join(&b, &room).await;
        // B never hears about what the owner does on A.
        b.redis.cut();
        let code = if delete {
            let path = format!("/api/rooms/{room}");
            assert_eq!(owner.delete(&a, &path).await.status, 204);
            4404
        } else {
            owner.reset_links(&a, &room).await;
            4403
        };
        assert_eq!(tab.closed(13 * SECOND).await, Some(code));
        b.redis.restore();
        // The next round needs a session on B.
        while guest.get(&b, "/api/me").await.status == 503 {
            tokio::time::sleep(SECOND / 10).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn r17_logout_closes_open_connections() {
    let world = World::new().await;
    let (a, b) = world.start_two().await;
    let mut owner = User::logged_in(&a, "owner").await;
    let room = owner.create_room(&a).await;
    let tab = owner.join(&b, &room).await;
    let mut elsewhere = User::logged_in(&a, "owner").await;
    let other_tab = elsewhere.join(&b, &room).await;
    owner.post(&a, "/auth/logout", json!({})).await;
    assert_eq!(tab.closed(13 * SECOND).await, Some(4401));
    assert!(other_tab.is_open(), "another session of the same user");
    assert_eq!(elsewhere.get(&a, "/api/me").await.status, 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn r13_a_guest_keeps_access_after_logging_in() {
    let world = World::new().await;
    let server = world.start().await;
    let mut owner = User::logged_in(&server, "owner").await;
    let (edited, viewed) = (
        owner.create_room(&server).await,
        owner.create_room(&server).await,
    );
    let mut guest = User::stranger();
    let (edit_link, _) = owner.links(&server, &edited).await;
    guest.open_link(&server, &edit_link).await;
    let (_, view_link) = owner.links(&server, &viewed).await;
    guest.open_link(&server, &view_link).await;
    guest.log_in(&server, 77, "someone").await;
    assert_eq!(guest.role(&server, &edited).await.unwrap(), "editor");
    assert_eq!(guest.role(&server, &viewed).await.unwrap(), "viewer");

    // An old guest role does not come back after a reset.
    let mut late = User::stranger();
    late.open_link(&server, &edit_link).await;
    owner.reset_links(&server, &edited).await;
    late.log_in(&server, 78, "late").await;
    assert_eq!(late.role(&server, &edited).await, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn r16_a_login_cannot_be_finished_in_another_browser() {
    let world = World::new().await;
    let server = world.start().await;
    // The attacker sends their own callback address to a victim.
    let mut attacker = User::stranger();
    let callback = attacker.approve_login(&server, 666, "attacker").await;
    let mut victim = User::stranger();
    let answer = victim.get(&server, &callback).await;
    assert_eq!(answer.status, 400);
    assert_eq!(victim.get(&server, "/api/me").await.status, 401);
}

#[tokio::test(flavor = "multi_thread")]
async fn r16_a_login_leads_only_to_our_own_pages() {
    let world = World::new().await;
    let server = world.start().await;
    let mut user = User::stranger();
    for next in [
        "//evil.example",
        "/%5Cevil.example",
        "https://evil.example",
        "/%0D%0Ax:1",
        "",
    ] {
        let path = format!("/auth/github?next={next}");
        assert_eq!(user.get(&server, &path).await.status, 400, "{next}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn r15_bad_titles_and_languages_are_refused() {
    let world = World::new().await;
    let server = world.start().await;
    let mut owner = User::logged_in(&server, "owner").await;
    let long = "x".repeat(101);
    for (title, language) in [
        ("", "python"),
        ("   ", "python"),
        ("a\nb", "python"),
        (&long, "python"),
        ("ok", "cobol"),
        ("ok", "Python"),
    ] {
        let body = json!({"title": title, "language": language});
        let answer = owner.post(&server, "/api/rooms", body).await;
        assert_eq!(answer.status, 400, "{title:?} {language}");
        assert!(answer.json()["error"].is_string());
    }
    let huge = json!({"title": "x".repeat(20_000), "language": "rust"});
    assert_eq!(owner.post(&server, "/api/rooms", huge).await.status, 400);
}
