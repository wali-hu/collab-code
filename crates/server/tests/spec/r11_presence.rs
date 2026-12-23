use serde_json::{Value, json};

use crate::harness::{Client, SECOND, User, World, within};

/// Everyone that this tab currently shows, by connection ID.
fn online(tab: &Client) -> Vec<Value> {
    let mut online: Vec<Value> = Vec::new();
    for message in &tab.state().messages {
        if message["t"] != "presence" {
            continue;
        }
        let removed = message["remove"].as_array().cloned().unwrap_or_default();
        online.retain(|person| !removed.contains(&person["conn_id"]));
        for person in message["upsert"].as_array().into_iter().flatten() {
            online.retain(|p| p["conn_id"] != person["conn_id"]);
            online.push(person.clone());
        }
    }
    online
}

fn find(tab: &Client, name: &str) -> Option<Value> {
    online(tab)
        .into_iter()
        .find(|person| person["name"] == name)
}

#[tokio::test(flavor = "multi_thread")]
async fn r11_people_on_another_instance_appear_with_their_cursor() {
    let world = World::new().await;
    let (a, b) = world.start_two().await;
    let mut alice = User::logged_in(&a, "alice").await;
    let room = alice.create_room(&a).await;
    let (edit_link, _) = alice.links(&a, &room).await;
    let mut bob = User::logged_in(&b, "bob").await;
    bob.open_link(&b, &edit_link).await;

    let alice_tab = alice.join(&a, &room).await;
    alice_tab.saved(alice_tab.append("hello")).await;
    let bob_tab = bob.join(&b, &room).await;
    within(SECOND, "alice sees bob", async || {
        find(&alice_tab, "bob").is_some()
    })
    .await;
    // Bob was not there when Alice joined, but has to see her as well.
    within(SECOND, "bob sees alice", async || {
        find(&bob_tab, "alice").is_some()
    })
    .await;
    let person = find(&alice_tab, "bob").unwrap();
    assert!(
        person["color"].as_str().unwrap().starts_with('#'),
        "{person}"
    );

    let cursor = json!({"t": "cursor", "anchor": "AQIDBA==", "head": "BQYHCA=="});
    bob_tab.send_text(&cursor.to_string());
    within(SECOND, "alice sees bob's cursor", async || {
        find(&alice_tab, "bob")
            .is_some_and(|p| p["anchor"] == cursor["anchor"] && p["head"] == cursor["head"])
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn r11_people_disappear_after_leaving_or_a_crash() {
    let world = World::new().await;
    let (a, mut b) = world.start_two().await;
    let mut alice = User::logged_in(&a, "alice").await;
    let room = alice.create_room(&a).await;
    let (edit_link, _) = alice.links(&a, &room).await;
    let tab = alice.join(&a, &room).await;
    let mut others = Vec::new();
    for name in ["bob", "carol"] {
        let mut user = User::logged_in(&b, name).await;
        user.open_link(&b, &edit_link).await;
        others.push(user.join(&b, &room).await);
        within(SECOND, name, async || find(&tab, name).is_some()).await;
    }
    drop(others.remove(0));
    within(2 * SECOND, "bob is gone", async || {
        find(&tab, "bob").is_none()
    })
    .await;
    assert!(find(&tab, "carol").is_some());

    b.crash().await;
    within(35 * SECOND, "carol is gone", async || {
        find(&tab, "carol").is_none()
    })
    .await;
    assert!(find(&tab, "alice").is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn r12_the_name_comes_from_the_session() {
    let world = World::new().await;
    let server = world.start().await;
    let mut alice = User::logged_in(&server, "alice").await;
    let room = alice.create_room(&server).await;
    let tab = alice.join(&server, &room).await;
    let welcome = tab
        .message(SECOND, "welcome", |m| m["t"] == "welcome")
        .await;
    assert_eq!(
        (&welcome["name"], &welcome["role"]),
        (&json!("alice"), &json!("owner"))
    );
    within(SECOND, "alice sees herself", async || {
        find(&tab, "alice")
            .is_some_and(|p| p["conn_id"] == welcome["conn_id"] && p["color"] == welcome["color"])
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn r12_a_cursor_with_an_identity_closes_with_4400() {
    let world = World::new().await;
    let server = world.start().await;
    let mut alice = User::logged_in(&server, "alice").await;
    let room = alice.create_room(&server).await;
    let watching = alice.join(&server, &room).await;
    for (field, value) in [("name", "root"), ("color", "#ff0000"), ("conn_id", "1")] {
        let tab = alice.join(&server, &room).await;
        let mut message = json!({"t": "cursor", "anchor": "AA==", "head": "AA=="});
        message[field] = json!(value);
        tab.send_text(&message.to_string());
        assert_eq!(tab.closed(5 * SECOND).await, Some(4400), "{field}");
    }
    assert!(online(&watching).iter().all(|p| p["name"] == "alice"));
    assert!(watching.is_open());
}
