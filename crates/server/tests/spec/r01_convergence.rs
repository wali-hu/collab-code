use std::time::Duration;

use crate::common::edit_from_numbers;
use crate::harness::{SECOND, User, World, converge};

#[tokio::test(flavor = "multi_thread")]
async fn r01_five_clients_on_two_instances_converge() {
    let world = World::new().await;
    let (a, b) = world.start_two().await;
    let mut owner = User::logged_in(&a, "owner").await;
    let room = owner.create_room(&a).await;

    let mut clients = Vec::new();
    for i in 0..5 {
        clients.push(owner.join([&a, &b][i % 2], &room).await);
    }
    // 200 edits each, just below the message rate limit.
    let mut last = [0; 5];
    for _ in 0..200 {
        for (client, last) in clients.iter().zip(&mut last) {
            let [at, delete, snippet] = [(); 3].map(|()| fastrand::usize(..));
            *last = client.edit_with(|text| vec![edit_from_numbers(text, at, delete, snippet)]);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    for (client, last) in clients.iter().zip(last) {
        client.saved(last).await;
    }
    // Newcomers show what the two servers themselves have.
    clients.push(owner.join(&a, &room).await);
    clients.push(owner.join(&b, &room).await);
    let text = converge(10 * SECOND, &clients.iter().collect::<Vec<_>>()).await;
    assert!(!text.is_empty());
}
