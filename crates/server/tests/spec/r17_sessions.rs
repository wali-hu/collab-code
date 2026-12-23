use serde_json::json;

use crate::harness::{User, World};

#[tokio::test(flavor = "multi_thread")]
async fn r17_login_starts_a_new_session_with_a_safe_cookie() {
    let world = World::new().await;
    let server = world.start().await;
    let mut owner = User::logged_in(&server, "owner").await;
    let room = owner.create_room(&server).await;
    let (edit_link, _) = owner.links(&server, &room).await;
    let mut user = User::stranger();
    user.open_link(&server, &edit_link).await;
    let guest = user.clone();
    assert!(guest.open_socket(&server, &room).await.is_ok());

    let response = user.log_in(&server, 7, "someone").await;
    assert_ne!(user.cookies, guest.cookies);
    let session = response
        .set_cookies
        .iter()
        .find(|cookie| cookie.starts_with("session="))
        .expect("a session cookie");
    let attributes: Vec<_> = session
        .split(';')
        .map(|a| a.trim().to_ascii_lowercase())
        .collect();
    for expected in ["httponly", "secure", "samesite=lax", "path=/"] {
        assert!(
            attributes.iter().any(|a| a == expected),
            "{expected} in {session}"
        );
    }
    // Whoever knew the old session does not get the new one.
    assert_eq!(guest.open_socket(&server, &room).await.err(), Some(401));
}

#[tokio::test(flavor = "multi_thread")]
async fn r17_a_session_ends_with_logout_on_every_instance() {
    let world = World::new().await;
    let (a, b) = world.start_two().await;
    let mut user = User::logged_in(&a, "someone").await;
    let mut copy = user.clone();
    assert_eq!(copy.get(&b, "/api/me").await.status, 200);
    assert_eq!(user.post(&a, "/auth/logout", json!({})).await.status, 204);
    assert_eq!(user.get(&a, "/api/me").await.status, 401);
    for server in [&a, &b] {
        assert_eq!(copy.get(server, "/api/me").await.status, 401);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn r17_a_tampered_cookie_is_refused() {
    let world = World::new().await;
    let server = world.start().await;
    let user = User::logged_in(&server, "someone").await;
    let session = user.cookies["session"].clone();
    for at in [0, session.len() / 2, session.len() - 2] {
        let mut changed = session.clone().into_bytes();
        changed[at] = if changed[at] == b'A' { b'B' } else { b'A' };
        let mut attacker = user.clone();
        let changed = String::from_utf8(changed).unwrap();
        attacker.cookies.insert("session".into(), changed);
        assert_eq!(attacker.get(&server, "/api/me").await.status, 401, "{at}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn r18_other_websites_cannot_act_for_a_user() {
    let world = World::new().await;
    let server = world.start().await;
    let mut user = User::logged_in(&server, "someone").await;
    let room = user.create_room(&server).await;
    let path = format!("/api/rooms/{room}");
    let origins = [
        None,
        Some("null"),
        Some("https://evil.example"),
        // Contain our address, but are other sites.
        Some("http://collab.test.evil.example"),
        Some("http://evil.collab.test"),
        Some("http://collab.test:81"),
        Some("https://collab.test"),
    ];
    for origin in origins {
        let mut foreign = user.clone();
        foreign.origin = origin.map(str::to_owned);
        assert_eq!(
            foreign.open_socket(&server, &room).await.err(),
            Some(403),
            "{origin:?}"
        );
        let body = json!({"title": "Hacked", "language": "python"});
        let answers = [
            foreign.post(&server, "/api/rooms", body.clone()).await,
            foreign.patch(&server, &path, body).await,
            foreign
                .post(&server, &format!("{path}/links/reset"), json!({}))
                .await,
            foreign.delete(&server, &path).await,
            foreign.post(&server, "/auth/logout", json!({})).await,
        ];
        assert_eq!(answers.map(|a| a.status.as_u16()), [403; 5], "{origin:?}");
    }
    // Nothing changed, and our own site still works.
    assert_eq!(user.get(&server, &path).await.json()["title"], "Test room");
    assert!(user.open_socket(&server, &room).await.is_ok());
}
