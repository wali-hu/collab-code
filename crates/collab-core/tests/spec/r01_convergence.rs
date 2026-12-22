//! R1: clients that have received the same edits show identical text.

use collab_core::{Frame, SyncEngine, first_divergence};
use wasm_bindgen_test::wasm_bindgen_test;

use crate::common::{apply_like_editor, edit, edit_from_numbers, engine};

const CLIENTS: usize = 5;
const EDITS_PER_CLIENT: usize = 200;

/// A copy of the document plus the text its editor would be showing.
struct Peer {
    engine: SyncEngine,
    editor: String,
    inbox: Vec<Vec<u8>>,
}

impl Peer {
    fn new(id: u64) -> Self {
        Self {
            engine: engine(id),
            editor: String::new(),
            inbox: Vec::new(),
        }
    }

    fn deliver_random(&mut self, rng: &mut fastrand::Rng) {
        if self.inbox.is_empty() {
            return;
        }
        let update = self.inbox.swap_remove(rng.usize(..self.inbox.len()));
        let edits = self.engine.apply_update(&update).expect("valid update");
        self.editor = apply_like_editor(&self.editor, &edits);
    }
}

/// Peers 0 to 4 are browsers, peers 5 and 6 are the two server instances.
#[wasm_bindgen_test(unsupported = test)]
fn r01_five_clients_and_two_servers_converge() {
    let mut rng = fastrand::Rng::with_seed(1);
    let mut peers: Vec<Peer> = (1..=CLIENTS as u64 + 2).map(Peer::new).collect();

    for _ in 0..EDITS_PER_CLIENT {
        for author in 0..CLIENTS {
            let text = peers[author].engine.text();
            let change = edit_from_numbers(&text, rng.usize(..), rng.usize(..), rng.usize(..));
            let update = peers[author]
                .engine
                .local_edit(std::slice::from_ref(&change))
                .expect("valid edit");
            peers[author].editor = apply_like_editor(&peers[author].editor, &[change]);

            for (i, peer) in peers.iter_mut().enumerate() {
                if i != author {
                    peer.inbox.push(update.clone());
                }
            }
            let receiver = rng.usize(..peers.len());
            peers[receiver].deliver_random(&mut rng);
        }
    }
    for peer in &mut peers {
        while !peer.inbox.is_empty() {
            peer.deliver_random(&mut rng);
        }
    }

    let engines: Vec<&SyncEngine> = peers.iter().map(|p| &p.engine).collect();
    assert_eq!(first_divergence(&engines), None);
    assert!(!peers[0].engine.text().is_empty());
    for (i, peer) in peers.iter().enumerate() {
        assert_eq!(peer.editor, peer.engine.text(), "editor of peer {i}");
    }
}

#[wasm_bindgen_test(unsupported = test)]
fn r01_withheld_update_is_detected() {
    let (mut a, mut b, mut c) = (engine(1), engine(2), engine(3));
    let first = a.local_edit(&[edit(0, 0, "hello")]).unwrap();
    b.apply_update(&first).unwrap();
    c.apply_update(&first).unwrap();
    assert_eq!(first_divergence(&[&a, &b, &c]), None);

    let withheld = a.local_edit(&[edit(5, 5, "!")]).unwrap();
    b.apply_update(&withheld).unwrap();
    assert_eq!(first_divergence(&[&a, &b, &c]), Some(2));

    c.apply_update(&withheld).unwrap();
    assert_eq!(first_divergence(&[&a, &b, &c]), None);
}

/// The reconnect sequence from section 5.3, with edits on both sides.
#[wasm_bindgen_test(unsupported = test)]
fn r01_sync_request_and_reply_bring_both_sides_up_to_date() {
    let (mut client, mut server) = (engine(1), engine(2));
    let shared = client.local_edit(&[edit(0, 0, "shared")]).unwrap();
    server.apply_update(&shared).unwrap();
    client.local_edit(&[edit(0, 0, "client ")]).unwrap();
    server.local_edit(&[edit(6, 6, " server")]).unwrap();

    let request = |e: &SyncEngine| {
        Frame::SyncRequest {
            state_vector: e.state_vector(),
        }
        .encode()
    };
    let to_client = server.receive(&request(&client)).unwrap().reply.unwrap();
    client.receive(&to_client).unwrap();
    let to_server = client.receive(&request(&server)).unwrap().reply.unwrap();
    server.receive(&to_server).unwrap();

    assert_eq!(client.text(), "client shared server");
    assert_eq!(server.text(), "client shared server");
}

#[cfg(not(target_arch = "wasm32"))]
mod properties {
    use proptest::prelude::*;

    use super::*;

    /// Three authors who edit without seeing each other's latest changes.
    type Script = Vec<(usize, usize, usize, usize, bool)>;

    fn updates_from(script: &Script) -> Vec<Vec<u8>> {
        let mut authors = [engine(1), engine(2), engine(3)];
        let mut updates = Vec::new();
        for &(author, at, delete, snippet, share) in script {
            let author = author % authors.len();
            let change = edit_from_numbers(&authors[author].text(), at, delete, snippet);
            let update = authors[author].local_edit(&[change]).unwrap();
            if share {
                // One other author sees this edit right away, the third does not.
                authors[(author + 1) % 3].apply_update(&update).unwrap();
            }
            updates.push(update);
        }
        updates
    }

    fn updates_and_order() -> impl Strategy<Value = (Vec<Vec<u8>>, Vec<usize>)> {
        prop::collection::vec(any::<(usize, usize, usize, usize, bool)>(), 1..40).prop_flat_map(
            |script| {
                let updates = updates_from(&script);
                // Every update appears twice, in random order.
                let order: Vec<usize> = (0..updates.len()).chain(0..updates.len()).collect();
                (Just(updates), Just(order).prop_shuffle())
            },
        )
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        #[test]
        fn r01_any_order_with_duplicates_gives_the_same_text(
            (updates, order) in updates_and_order()
        ) {
            let (mut in_order, mut shuffled) = (engine(10), engine(11));
            let mut editor = String::new();
            for update in &updates {
                in_order.apply_update(update).unwrap();
            }
            for i in order {
                let edits = shuffled.apply_update(&updates[i]).unwrap();
                editor = apply_like_editor(&editor, &edits);
            }
            prop_assert_eq!(in_order.text(), shuffled.text());
            prop_assert_eq!(editor, shuffled.text());
        }
    }
}
