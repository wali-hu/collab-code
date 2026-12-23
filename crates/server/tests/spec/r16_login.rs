use crate::harness::{SECOND, User, World};

#[tokio::test(flavor = "multi_thread")]
async fn r16_a_second_login_finds_the_same_user_after_a_rename() {
    let world = World::new().await;
    let server = world.start().await;
    let mut before = User::stranger();
    before.log_in(&server, 42, "old-name").await;
    let first = before.get(&server, "/api/me").await.json();
    assert_eq!(first["login"], "old-name");
    assert_eq!(first["avatar_url"], "https://avatars.example/42");
    let room = before.create_room(&server).await;

    let mut after = User::stranger();
    after.log_in(&server, 42, "new-name").await;
    let second = after.get(&server, "/api/me").await.json();
    assert_eq!(
        (&second["id"], second["login"].as_str()),
        (&first["id"], Some("new-name"))
    );
    assert_eq!(after.role(&server, &room).await.as_deref(), Some("owner"));

    // Someone else who now has the old name is another user.
    let mut other = User::stranger();
    other.log_in(&server, 43, "old-name").await;
    assert_ne!(
        other.get(&server, "/api/me").await.json()["id"],
        first["id"]
    );
    assert_eq!(other.role(&server, &room).await, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn r16_a_login_with_an_invalid_state_is_refused() {
    let mut world = World::new().await;
    world.set("OAUTH_STATE_SECONDS", "3");
    let server = world.start().await;
    let with_state = |callback: &str, state: Option<&str>| {
        let (path, query) = callback.split_once('?').unwrap();
        let pairs = url::form_urlencoded::parse(query.as_bytes()).filter(|(k, _)| k != "state");
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        query
            .extend_pairs(pairs)
            .extend_pairs(state.map(|s| ("state", s)));
        format!("{path}?{}", query.finish())
    };

    let mut user = User::stranger();
    for state in [None, Some(""), Some("wrong")] {
        let callback = user.approve_login(&server, 1, "someone").await;
        let answer = user.get(&server, &with_state(&callback, state)).await;
        assert_eq!(answer.status, 400, "{state:?}");
    }
    // The state belongs to the browser that started the login.
    let callback = user.approve_login(&server, 1, "someone").await;
    let mut victim = User::stranger();
    assert_eq!(victim.get(&server, &callback).await.status, 400);
    assert_eq!(victim.get(&server, "/api/me").await.status, 401);

    let expired = user.approve_login(&server, 1, "someone").await;
    tokio::time::sleep(4 * SECOND).await;
    assert_eq!(user.get(&server, &expired).await.status, 400);
    assert_eq!(user.get(&server, "/api/me").await.status, 401);

    // A used state does not work again, not even for the same browser.
    let used = user.approve_login(&server, 1, "someone").await;
    assert_eq!(user.get(&server, &used).await.status, 303);
    assert_eq!(user.get(&server, "/api/me").await.status, 200);
    assert_eq!(user.get(&server, &used).await.status, 400);
}

#[tokio::test(flavor = "multi_thread")]
async fn r16_a_cancelled_login_returns_to_the_landing_page() {
    let world = World::new().await;
    let server = world.start().await;
    let mut user = User::stranger();
    let start = user.get(&server, "/auth/github").await;
    let authorize: url::Url = start.location.unwrap().parse().unwrap();
    let state = authorize
        .query_pairs()
        .find(|(k, _)| k == "state")
        .unwrap()
        .1;
    let callback = format!("/auth/callback?error=access_denied&state={state}");
    let answer = user.get(&server, &callback).await;
    assert_eq!(answer.status, 303);
    assert!(answer.location.unwrap().ends_with("/?login=cancelled"));
    assert_eq!(user.get(&server, "/api/me").await.status, 401);
}

/// A link to our login must not send people to another site afterwards.
#[tokio::test(flavor = "multi_thread")]
async fn r16_login_returns_only_to_our_own_pages() {
    let world = World::new().await;
    let server = world.start().await;
    let foreign = [
        "https://evil.example/",
        "//evil.example/",
        "/\\evil.example",
        "/\t/evil.example",
    ];
    for next in foreign {
        let next: String = url::form_urlencoded::byte_serialize(next.as_bytes()).collect();
        let answer = User::stranger()
            .get(&server, &format!("/auth/github?next={next}"))
            .await;
        assert_eq!(answer.status, 400, "{next}");
    }
}
