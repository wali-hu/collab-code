use serde_json::json;

use crate::harness::{SECOND, User, World};

#[tokio::test(flavor = "multi_thread")]
async fn r15_the_owner_can_rename_and_delete() {
    let world = World::new().await;
    let (a, b) = world.start_two().await;
    let mut owner = User::logged_in(&a, "owner").await;
    let room = owner.create_room(&a).await;
    let path = format!("/api/rooms/{room}");
    let renamed = owner.patch(&a, &path, json!({"title": "New"})).await;
    assert_eq!(renamed.status, 200);
    assert_eq!(owner.get(&b, &path).await.json()["title"], "New");

    let (edit_link, _) = owner.links(&a, &room).await;
    let mut guest = User::stranger();
    guest.open_link(&b, &edit_link).await;
    let tabs = [owner.join(&a, &room).await, guest.join(&b, &room).await];
    assert_eq!(owner.delete(&a, &path).await.status, 204);
    for tab in &tabs {
        assert_eq!(tab.closed(2 * SECOND).await, Some(4404));
    }
    for user in [&mut owner, &mut guest] {
        assert_eq!(user.get(&b, &path).await.status, 404);
        assert_eq!(user.get(&b, &format!("/r/{room}")).await.status, 404);
        assert_eq!(user.open_socket(&b, &room).await.err(), Some(404));
    }
    assert_eq!(User::stranger().get(&b, &edit_link).await.status, 404);
}

#[tokio::test(flavor = "multi_thread")]
async fn r15_others_cannot_change_a_room() {
    let world = World::new().await;
    let server = world.start().await;
    let mut owner = User::logged_in(&server, "owner").await;
    let room = owner.create_room(&server).await;
    let links = owner.links(&server, &room).await;
    let (mut guest, mut viewer) = (User::stranger(), User::stranger());
    guest.open_link(&server, &links.0).await;
    viewer.open_link(&server, &links.1).await;
    let mut editor = User::logged_in(&server, "editor").await;
    editor.open_link(&server, &links.0).await;
    let outsider = User::logged_in(&server, "outsider").await;

    let path = format!("/api/rooms/{room}");
    for (mut user, expected) in [(guest, 403), (viewer, 403), (editor, 403), (outsider, 404)] {
        let title = json!({"title": "Hacked"});
        let answers = [
            user.patch(&server, &path, title).await,
            user.delete(&server, &path).await,
            user.get(&server, &format!("{path}/links")).await,
            user.post(&server, &format!("{path}/links/reset"), json!({}))
                .await,
        ];
        assert_eq!(
            answers.map(|a| a.status.as_u16()),
            [expected; 4],
            "{}",
            user.login
        );
    }
    assert_eq!(owner.get(&server, &path).await.json()["title"], "Test room");
    assert_eq!(owner.links(&server, &room).await, links);
}
