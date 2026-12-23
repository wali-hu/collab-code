//! Long random sessions with undo, lost connections and late updates.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use collab_core::{Frame, SyncEngine, first_divergence};
use wasm_bindgen_test::wasm_bindgen_test;

use crate::common::{apply_like_editor, edit, edit_from_numbers, engine};

struct Client {
    engine: SyncEngine,
    editor: String,
    online: bool,
}

impl Client {
    fn check(&self) {
        assert_eq!(self.editor, self.engine.text());
    }

    fn receive(&mut self, frame: &[u8]) -> Option<Vec<u8>> {
        let received = self.engine.receive(frame).expect("honest frame");
        self.editor = apply_like_editor(&self.editor, &received.edits);
        self.check();
        received.reply
    }
}

fn request(engine: &SyncEngine) -> Vec<u8> {
    let state_vector = engine.state_vector();
    Frame::SyncRequest { state_vector }.encode()
}

fn session(seed: u64) {
    let mut rng = fastrand::Rng::with_seed(seed);
    let time = Arc::new(AtomicU64::new(0));
    let clock = |time: &Arc<AtomicU64>| {
        let time = Arc::clone(time);
        Arc::new(move || time.load(Ordering::Relaxed))
    };
    let mut server = SyncEngine::new(100, clock(&time));
    let mut clients: Vec<Client> = (1..=4)
        .map(|id| Client {
            engine: SyncEngine::new(id, clock(&time)),
            editor: String::new(),
            online: true,
        })
        .collect();

    for step in 0..400 {
        time.fetch_add(rng.u64(0..400), Ordering::Relaxed);
        let author = rng.usize(..clients.len());
        let client = &mut clients[author];
        let update = match rng.u8(..12) {
            0 => {
                client.online = !client.online;
                if client.online {
                    // The reconnect sequence from section 5.3.
                    let reply = server.receive(&request(&client.engine)).unwrap().reply;
                    client.receive(&reply.unwrap());
                    let missing = client.receive(&request(&server)).unwrap();
                    server.receive(&missing).expect("honest frame");
                    let Ok(Frame::SyncReply { update, .. }) = Frame::decode(&missing, usize::MAX)
                    else {
                        panic!("expected a sync reply");
                    };
                    Some(update)
                } else {
                    None
                }
            }
            choice @ 1..=4 => {
                let change = if choice < 4 {
                    client.engine.undo()
                } else {
                    client.engine.redo()
                };
                change.map(|change| {
                    client.editor = apply_like_editor(&client.editor, &change.edits);
                    change.update
                })
            }
            _ => {
                let edit =
                    edit_from_numbers(&client.editor, rng.usize(..), rng.usize(..), rng.usize(..));
                let edits = [edit];
                client.editor = apply_like_editor(&client.editor, &edits);
                Some(client.engine.local_edit(&edits).expect("valid edit"))
            }
        };
        client.check();
        let (true, Some(update)) = (client.online, update) else {
            continue;
        };
        let frame = Frame::Update { seq: step, update }.encode();
        server.receive(&frame).expect("honest frame");
        for (i, other) in clients.iter_mut().enumerate() {
            if i != author && other.online {
                other.receive(&frame);
            }
        }
    }

    for client in &mut clients {
        let missing = client.receive(&request(&server)).unwrap();
        server.receive(&missing).expect("honest frame");
    }
    for client in &mut clients {
        let reply = server.receive(&request(&client.engine)).unwrap().reply;
        client.receive(&reply.unwrap());
    }
    let mut copies = vec![&server];
    copies.extend(clients.iter().map(|c| &c.engine));
    assert_eq!(first_divergence(&copies), None);
}

fn sessions(part: u64) {
    let seeds = if cfg!(target_arch = "wasm32") { 1 } else { 15 };
    for seed in 0..seeds {
        session(seed * 4 + part);
    }
}

// In parts, so that they run in parallel.
#[wasm_bindgen_test(unsupported = test)]
fn random_sessions_converge_1() {
    sessions(0);
}

#[wasm_bindgen_test(unsupported = test)]
fn random_sessions_converge_2() {
    sessions(1);
}

#[wasm_bindgen_test(unsupported = test)]
fn random_sessions_converge_3() {
    sessions(2);
}

#[wasm_bindgen_test(unsupported = test)]
fn random_sessions_converge_4() {
    sessions(3);
}

/// Redis can lose a message between two servers. The later edit then arrives
/// without the earlier one, and the repair step has to close the gap.
#[wasm_bindgen_test(unsupported = test)]
fn a_lost_update_is_repaired_for_everyone() {
    let mut author = engine(1);
    let base = author.local_edit(&[edit(0, 0, "ab")]).unwrap();
    // Each case: a lost edit, then one that arrives.
    for (lost, seen) in [
        (edit(0, 0, "1"), edit(3, 3, "2")),
        (edit(2, 2, "1"), edit(3, 3, "2")),
        (edit(1, 2, ""), edit(0, 0, "2")),
    ] {
        let (mut a, mut b, mut newcomer) = (engine(2), engine(3), engine(4));
        a.apply_update(&base).unwrap();
        b.apply_update(&base).unwrap();
        a.local_edit(&[lost]).unwrap();
        let seen = a.local_edit(&[seen]).unwrap();
        b.apply_update(&seen).unwrap();

        let reply = b.receive(&request(&newcomer)).unwrap().reply.unwrap();
        newcomer.receive(&reply).unwrap();
        // Repair between servers, then the broadcast to connected clients.
        let repair = a.receive(&request(&b)).unwrap().reply.unwrap();
        b.receive(&repair).unwrap();
        newcomer.receive(&repair).unwrap();
        assert_eq!(first_divergence(&[&a, &b, &newcomer]), None);
    }
}

/// The server moves documents between threads.
#[wasm_bindgen_test(unsupported = test)]
fn an_engine_can_move_to_another_thread() {
    fn check<T: Send>() {}
    check::<SyncEngine>();
}

/// Undo keeps deleted text in memory. That is private to this copy: it must not
/// use up the size limit, and others must not receive it.
#[wasm_bindgen_test(unsupported = test)]
fn text_kept_only_for_undo_is_neither_counted_nor_sent() {
    let (mut client, mut server) = (engine(1), engine(2));
    let start = client.local_edit(&[edit(0, 0, "start")]).unwrap();
    server.apply_update(&start).unwrap();
    // Offline, someone pastes and deletes 10 MB in total.
    let paste = "a".repeat(200_000);
    for i in 0..50 {
        client
            .local_edit(&[edit(0, 0, &paste)])
            .unwrap_or_else(|error| panic!("paste {i}: {error}"));
        client.local_edit(&[edit(0, 200_000, "")]).unwrap();
    }
    client.local_edit(&[edit(5, 5, "!")]).unwrap();
    let reply = client.receive(&request(&server)).unwrap().reply.unwrap();
    assert!(reply.len() < 10_000, "{} bytes", reply.len());
    server.receive(&reply).unwrap();
    assert_eq!(server.text(), "start!");
    // Everything can still be undone here.
    while client.undo().is_some() {}
    assert_eq!(client.text(), "");
    while client.redo().is_some() {}
    assert_eq!(client.text(), "start!");
}
