use serde_json::Value;

use crate::harness::{SECOND, User, World, within};

#[tokio::test(flavor = "multi_thread")]
async fn r34_logs_describe_requests_without_private_content() {
    let world = World::new().await;
    let server = world.start().await;
    let mut owner = User::stranger();
    let callback = owner.approve_login(&server, 5, "owner").await;
    let answer = owner.get(&server, &callback).await;
    assert_eq!(answer.status, 303);
    let room = owner.create_room(&server).await;
    let (edit_link, _) = owner.links(&server, &room).await;
    let mut guest = User::stranger();
    guest.open_link(&server, &edit_link).await;
    let tab = guest.join(&server, &room).await;
    tab.saved(tab.append("PRIVATE-DOCUMENT-TEXT")).await;
    // Errors must not repeat private input either.
    guest
        .get(&server, &format!("/r/{room}?k=WRONG-BUT-PRIVATE-TOKEN"))
        .await;
    tab.send_text(r#"{"t":"PRIVATE-MESSAGE"}"#);
    tab.closed(5 * SECOND).await;
    owner.get(&server, &format!("/api/rooms/{room}")).await;

    let find_request = || {
        let logs = server.logs();
        let lines = logs
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok());
        lines.into_iter().find(|line| {
            line["room_id"] == *room
                && line["status"] == 200
                && line["request_id"].is_string()
                && line["duration_ms"].is_number()
        })
    };
    within(5 * SECOND, "the request is logged", async || {
        find_request().is_some()
    })
    .await;

    let callback: url::Url = format!("http://x{callback}").parse().unwrap();
    let code = callback.query_pairs().find(|(k, _)| k == "code").unwrap().1;
    let private = [
        ("session", owner.cookies["session"].as_str()),
        ("guest session", &guest.cookies["session"]),
        ("link token", edit_link.split_once("?k=").unwrap().1),
        ("wrong token", "WRONG-BUT-PRIVATE-TOKEN"),
        ("OAuth code", &code),
        ("document", "PRIVATE-DOCUMENT-TEXT"),
        ("message", "PRIVATE-MESSAGE"),
    ];
    let logs = server.logs();
    for (name, value) in private {
        assert!(
            !value.is_empty() && !logs.contains(value),
            "{name} is in the logs"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn r34_production_needs_real_secrets() {
    let example = std::fs::read_to_string("../../.env.example").unwrap();
    for name in ["SESSION_SECRET", "LINK_SECRET", "OAUTH_CLIENT_SECRET"] {
        let line = example.lines().find(|l| l.starts_with(&format!("{name}=")));
        let example = line.unwrap().split_once('=').unwrap().1;
        for value in [None, Some(""), Some("short"), Some(example)] {
            let mut world = World::new().await;
            world.set("APP_ENV", "production");
            world.unset("RATE_LIMITS");
            match value {
                Some(value) => world.set(name, value),
                None => world.unset(name),
            }
            let mut server = world.launch().await;
            let status = server.exit_status(5 * SECOND).await;
            assert!(!status.success(), "{name}={value:?}");
            // Says which one, and never what it contains.
            within(SECOND, "a helpful message", async || {
                server.logs().contains(name)
            })
            .await;
            if let Some(value) = value.filter(|v| !v.is_empty()) {
                assert!(!server.logs().contains(value), "{}", server.logs());
            }
        }
    }
    // With real secrets it starts.
    let mut world = World::new().await;
    world.set("APP_ENV", "production");
    world.set("PUBLIC_URL", "https://collab.test");
    world.unset("RATE_LIMITS");
    world.start().await;
}
