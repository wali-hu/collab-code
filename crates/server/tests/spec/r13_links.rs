use crate::harness::{SECOND, User, World};

#[tokio::test(flavor = "multi_thread")]
async fn r13_a_link_gives_the_role_it_was_made_for() {
    let world = World::new().await;
    let server = world.start().await;
    let mut owner = User::logged_in(&server, "owner").await;
    let room = owner.create_room(&server).await;
    let (edit_link, view_link) = owner.links(&server, &room).await;
    for (link, role) in [(&edit_link, "editor"), (&view_link, "viewer")] {
        let mut guest = User::stranger();
        guest.open_link(&server, link).await;
        assert_eq!(guest.role(&server, &room).await.as_deref(), Some(role));
        let mut member = User::logged_in(&server, role).await;
        member.open_link(&server, link).await;
        assert_eq!(member.role(&server, &room).await.as_deref(), Some(role));
    }
    // A weaker link takes nothing away.
    let mut editor = User::stranger();
    editor.open_link(&server, &edit_link).await;
    editor.open_link(&server, &view_link).await;
    assert_eq!(editor.role(&server, &room).await.as_deref(), Some("editor"));
    owner.open_link(&server, &view_link).await;
    assert_eq!(owner.role(&server, &room).await.as_deref(), Some("owner"));
}

#[tokio::test(flavor = "multi_thread")]
async fn r13_altered_links_are_not_found() {
    let world = World::new().await;
    let server = world.start().await;
    let mut owner = User::logged_in(&server, "owner").await;
    let room = owner.create_room(&server).await;
    let other_room = owner.create_room(&server).await;
    let (edit_link, view_link) = owner.links(&server, &room).await;
    let (other_link, _) = owner.links(&server, &other_room).await;
    let token = |link: &str| link.split_once("?k=").unwrap().1.to_owned();

    let mut links = vec![
        format!("/r/{room}?k="),
        format!("/r/{room}?k={}", token(&other_link)),
        format!("/r/{other_room}?k={}", token(&edit_link)),
    ];
    // A view token whose readable part claims "edit", if there is such a part.
    links.push(view_link.replace("view", "edit"));
    // Every single changed character has to matter.
    let start = edit_link.len() - token(&edit_link).len();
    for at in start..edit_link.len() {
        let replacement = if &edit_link[at..=at] == "A" { "B" } else { "A" };
        let mut link = edit_link.clone();
        link.replace_range(at..=at, replacement);
        links.push(link);
    }
    for link in links.iter().filter(|&link| *link != view_link) {
        let mut stranger = User::stranger();
        assert_eq!(stranger.get(&server, link).await.status, 404, "{link}");
        assert_eq!(stranger.role(&server, &room).await, None, "{link}");
        assert_eq!(stranger.role(&server, &other_room).await, None, "{link}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn r13_a_room_without_a_link_is_not_found() {
    let world = World::new().await;
    let server = world.start().await;
    let mut owner = User::logged_in(&server, "owner").await;
    let room = owner.create_room(&server).await;
    let missing = "00000000-0000-4000-8000-000000000000";
    let mut other = User::logged_in(&server, "other").await;
    // A real room and one that does not exist look the same.
    let mut answers = Vec::new();
    for id in [room.as_str(), missing] {
        assert_eq!(
            User::stranger()
                .get(&server, &format!("/r/{id}"))
                .await
                .status,
            404
        );
        let page = other.get(&server, &format!("/r/{id}")).await;
        let api = other.get(&server, &format!("/api/rooms/{id}")).await;
        assert_eq!((page.status.as_u16(), api.status.as_u16()), (404, 404));
        assert_eq!(other.open_socket(&server, id).await.err(), Some(404));
        answers.push((page.body.replace(id, ""), api.body.replace(id, "")));
    }
    assert_eq!(answers[0], answers[1]);
    // Without any session the WebSocket asks for one first.
    let stranger = User::stranger();
    assert_eq!(stranger.open_socket(&server, &room).await.err(), Some(401));
}

#[tokio::test(flavor = "multi_thread")]
async fn r14_reset_links_end_access_through_the_old_ones() {
    let world = World::new().await;
    let (a, b) = world.start_two().await;
    let mut owner = User::logged_in(&a, "owner").await;
    let room = owner.create_room(&a).await;
    let old = owner.links(&a, &room).await;
    let owner_tab = owner.join(&b, &room).await;
    let mut guests = Vec::new();
    for (server, link) in [(&a, &old.0), (&b, &old.0), (&b, &old.1)] {
        let mut guest = User::stranger();
        guest.open_link(server, link).await;
        let tab = guest.join(server, &room).await;
        guests.push((guest, tab));
    }

    let new = owner.reset_links(&a, &room).await;
    for (guest, tab) in &mut guests {
        assert_eq!(tab.closed(2 * SECOND).await, Some(4403));
        assert_eq!(guest.role(&b, &room).await, None);
    }
    assert!(owner_tab.is_open());
    for link in [&old.0, &old.1] {
        assert_eq!(User::stranger().get(&b, link).await.status, 404);
    }
    for (link, role) in [(&new.0, "editor"), (&new.1, "viewer")] {
        let mut guest = User::stranger();
        guest.open_link(&b, link).await;
        assert_eq!(guest.role(&b, &room).await.as_deref(), Some(role));
    }
    assert_eq!(owner.links(&b, &room).await, new);
}
