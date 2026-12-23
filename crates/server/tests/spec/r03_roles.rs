use collab_core::Frame;

use crate::harness::{SECOND, User, World};

#[tokio::test(flavor = "multi_thread")]
async fn r03_edits_by_an_editor_reach_a_viewer() {
    let world = World::new().await;
    let server = world.start().await;
    let mut owner = User::logged_in(&server, "owner").await;
    let room = owner.create_room(&server).await;
    let (edit_link, view_link) = owner.links(&server, &room).await;
    let (mut editor, mut viewer) = (User::stranger(), User::stranger());
    editor.open_link(&server, &edit_link).await;
    viewer.open_link(&server, &view_link).await;

    let watching = viewer.join(&server, &room).await;
    let typing = editor.join(&server, &room).await;
    typing.append("from the editor");
    watching.shows(5 * SECOND, "from the editor").await;
    assert!(watching.is_open());
}

#[tokio::test(flavor = "multi_thread")]
async fn r03_edits_by_a_viewer_are_refused_with_4403() {
    let world = World::new().await;
    let server = world.start().await;
    let mut owner = User::logged_in(&server, "owner").await;
    let room = owner.create_room(&server).await;
    let (_, view_link) = owner.links(&server, &room).await;
    let mut viewer = User::stranger();
    viewer.open_link(&server, &view_link).await;
    let owner_tab = owner.join(&server, &room).await;
    owner_tab.saved(owner_tab.append("original")).await;

    let as_update = |seq, update| Frame::Update { seq, update };
    let as_reply = |seq, update| Frame::SyncReply { seq, update };
    for frame in [as_update as fn(u32, Vec<u8>) -> Frame, as_reply] {
        let tab = viewer.join(&server, &room).await;
        let edit = crate::common::edit(0, 8, "hacked");
        let update = tab.state().engine.local_edit(&[edit]).unwrap();
        tab.send(frame(1, update).encode());
        assert_eq!(tab.closed(5 * SECOND).await, Some(4403));
    }
    let newcomer = owner.join(&server, &room).await;
    assert_eq!(newcomer.text(), "original");
    assert_eq!(owner_tab.text(), "original");
}
