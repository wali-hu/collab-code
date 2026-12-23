//! Measures how large the stored state gets (docs/SPEC.md, section 5.6).
//!
//! Needs optimized code. The numbers in the specification come from:
//! `KEYS=500000 ROUNDS=20 cargo test --release --test state_size -- --nocapture`
//! Without these variables it is a short run that only checks the growth.
#![cfg(all(not(target_arch = "wasm32"), not(debug_assertions)))]

use std::sync::Arc;

use collab_core::{Frame, Limits, SyncEngine, TextEdit};
use fastrand::Rng;

const KIB: usize = 1024;
const LINE: &str = "    let total = items.iter().map(|item| item.price).sum();\n";

fn engine(client_id: u64) -> SyncEngine {
    // Without a state limit, to see how far it would grow.
    let limits = Limits {
        max_state_bytes: usize::MAX / 4,
        ..Limits::for_browser()
    };
    SyncEngine::with_limits(client_id, Arc::new(|| 0_u64), limits)
}

fn reply(from: &mut SyncEngine, state_vector: Vec<u8>) -> Vec<u8> {
    let request = Frame::SyncRequest { state_vector }.encode();
    from.receive(&request).unwrap().reply.unwrap()
}

fn sync(to: &mut SyncEngine, from: &mut SyncEngine) {
    let missing = reply(from, to.state_vector());
    to.receive(&missing).unwrap();
}

/// A new connection gets a random 53-bit client ID, as in the browser.
fn connect(rng: &mut Rng, server: &mut SyncEngine) -> SyncEngine {
    let mut client = engine(rng.u64(..1 << 53));
    sync(&mut client, server);
    client
}

struct Person {
    engine: SyncEngine,
    length: u32,
    cursor: u32,
    until_jump: u32,
}

impl Person {
    fn new(engine: SyncEngine) -> Self {
        let length = engine.text().len() as u32;
        Self {
            engine,
            length,
            cursor: 0,
            until_jump: 0,
        }
    }

    fn replace(&mut self, from: u32, to: u32, insert: &str) {
        let insert = insert.to_owned();
        self.length = self.length - (to - from) + insert.len() as u32;
        self.cursor = from + insert.len() as u32;
        self.engine
            .local_edit(&[TextEdit { from, to, insert }])
            .unwrap();
    }

    /// Types in bursts at one place, fixes mistakes, then moves elsewhere.
    /// Three of ten keystrokes delete, in runs like a held backspace key.
    ///
    /// Runs are applied as one edit unless `one_by_one` is set. yrs stores both
    /// in the same way, which `runs_and_single_keys_take_the_same_space` checks.
    fn type_keys(&mut self, rng: &mut Rng, keys: u32, keys_per_place: u32, one_by_one: bool) {
        let mut left = keys;
        while left > 0 {
            if self.until_jump == 0 {
                self.until_jump = rng.u32(1..2 * keys_per_place);
                self.cursor = rng.u32(..=self.length);
            }
            let run = rng.u32(1..=10).min(left);
            let deletes = rng.u32(..10) < 3;
            let steps = if one_by_one { run } else { 1 };
            for _ in 0..steps {
                let keys = run / steps;
                if deletes {
                    let from = self.cursor.saturating_sub(keys);
                    self.replace(from, self.cursor, "");
                } else {
                    self.replace(self.cursor, self.cursor, &"x".repeat(keys as usize));
                }
            }
            left -= run;
            self.until_jump = self.until_jump.saturating_sub(run);
        }
    }
}

struct Sizes {
    text: usize,
    state: usize,
    /// What a client sends on reconnect if it has nothing new.
    empty_reply: usize,
}

fn measure(name: &str, server: &mut SyncEngine) -> Sizes {
    let state_vector = server.state_vector();
    let sizes = Sizes {
        text: server.text().len(),
        state: reply(server, vec![0]).len(),
        empty_reply: reply(server, state_vector).len(),
    };
    println!(
        "{name}: text {} KiB, state {} KiB, reply with nothing new {} KiB",
        sizes.text / KIB,
        sizes.state / KIB,
        sizes.empty_reply / KIB
    );
    sizes
}

/// Three people type at the same time, and reconnect after 1,000 keys each.
fn typing(keys: u32, keys_per_place: u32, one_by_one: bool) -> SyncEngine {
    let mut rng = Rng::with_seed(1);
    let mut server = engine(1);
    let start = LINE.repeat(100 * KIB / LINE.len());
    let mut author = Person::new(engine(2));
    author.replace(0, 0, &start);
    sync(&mut server, &mut author.engine);
    for _ in 0..keys / 3_000 {
        let mut people = [(); 3].map(|()| Person::new(connect(&mut rng, &mut server)));
        for person in &mut people {
            person.type_keys(&mut rng, 1_000, keys_per_place, one_by_one);
        }
        for person in &mut people {
            sync(&mut server, &mut person.engine);
        }
    }
    server
}

#[test]
fn runs_and_single_keys_take_the_same_space() {
    let [single, runs] = [true, false].map(|one_by_one| {
        let mut server = typing(9_000, 40, one_by_one);
        measure("9,000 keys", &mut server).state
    });
    assert!(single.abs_diff(runs) < single / 100, "{single} and {runs}");
}

/// At four bytes per key, 500,000 keys would reach the limit of 2 MiB.
fn check_growth(keys_per_place: u32) {
    let keys = setting("KEYS", 30_000);
    let mut server = typing(keys, keys_per_place, false);
    let name = format!("{keys} keys, {keys_per_place} per place");
    let sizes = measure(&name, &mut server);
    assert!(sizes.state < 100 * KIB + 4 * keys as usize);
}

#[test]
fn typical_typing() {
    check_growth(40);
}

#[test]
fn scattered_typing() {
    check_growth(10);
}

#[test]
fn large_pastes_and_deletions() {
    let mut rng = Rng::with_seed(2);
    let mut server = typing(3_000, 40, false);
    for _ in 0..50 {
        let mut person = Person::new(connect(&mut rng, &mut server));
        for _ in 0..10 {
            let lines = rng.usize(100..2_000);
            let at = rng.u32(..=person.length);
            person.replace(at, at, &LINE.repeat(lines));
            person.type_keys(&mut rng, 20, 10, false);
            // Deletes as much as was pasted, but somewhere else.
            let length = (lines * LINE.len()) as u32;
            let from = rng.u32(..=person.length - length);
            person.replace(from, from + length, "");
        }
        sync(&mut server, &mut person.engine);
    }
    let sizes = measure("500 pastes and deletions of 6 to 110 KiB", &mut server);
    assert!(sizes.state < 2 * sizes.text);
}

#[test]
fn replacing_all_matches_again_and_again() {
    let mut rng = Rng::with_seed(3);
    let mut server = typing(3_000, 40, false);
    for round in 0..setting("ROUNDS", 3) {
        let before = measure("before", &mut server).state;
        let mut client = connect(&mut rng, &mut server);
        let word = ["item", "entry"];
        let text = client.text();
        let edits: Vec<_> = text
            .match_indices(word[round as usize % 2])
            .map(|(at, found)| TextEdit {
                from: at as u32,
                to: (at + found.len()) as u32,
                insert: word[(round as usize + 1) % 2].to_owned(),
            })
            .collect();
        assert!(edits.len() > 1_000);
        client.local_edit(&edits).unwrap();
        sync(&mut server, &mut client);
        let name = format!("round {} with {} replacements", round + 1, edits.len());
        let grown = measure(&name, &mut server).state.saturating_sub(before);
        // Two neighbour IDs and a header for each replaced word.
        assert!(grown < 30 * edits.len(), "{grown} bytes");
    }
}
fn setting(name: &str, default: u32) -> u32 {
    std::env::var(name).map_or(default, |value| value.parse().unwrap())
}

/// The largest reply an honest client can send: the document is as full of
/// deleted pieces as the limit allows, and the client pasted while offline as
/// much text as still fits.
#[test]
fn the_largest_sync_reply_fits_into_one_frame() {
    let limits = Limits::default();
    let mut rng = Rng::with_seed(4);
    let new = |id| SyncEngine::with_limits(id, Arc::new(|| 0_u64), Limits::for_browser());
    let mut largest = 0;
    // The size of a deleted piece in the state and in the reply differs, so
    // this tries several patterns: (kept, deleted) characters.
    for (kept, deleted) in [(1, 1), (1, 3), (3, 1), (10, 10)] {
        let mut server = SyncEngine::with_limits(1, Arc::new(|| 0_u64), limits);
        let mut client = new(rng.u64(..1 << 53));
        let step = kept + deleted;
        'full: loop {
            // At the start, where yrs finds positions fastest.
            let length = 10_000;
            let paste = TextEdit {
                from: 0,
                to: 0,
                insert: "a".repeat(length),
            };
            let holes: Vec<_> = (0..length as u32 / step)
                .map(|i| TextEdit {
                    from: i * step,
                    to: i * step + deleted,
                    insert: String::new(),
                })
                .collect();
            for edits in [&[paste][..]].into_iter().chain(holes.chunks(1_000).rev()) {
                let Ok(update) = client.local_edit(edits) else {
                    break 'full;
                };
                if server.apply_update(&update).is_err() {
                    break 'full;
                }
            }
        }
        let state = reply(&mut server, vec![0]).len();
        let mut offline = new(rng.u64(..1 << 53));
        sync(&mut offline, &mut server);
        let room_for = |size: usize| {
            (limits.max_text_bytes - offline.text().len())
                .min(limits.max_state_bytes - state - size)
        };
        let insert = "b".repeat(room_for(400));
        let pasted = insert.len();
        offline
            .local_edit(&[TextEdit {
                from: 0,
                to: 0,
                insert,
            }])
            .unwrap();
        let answer = reply(&mut offline, server.state_vector());
        println!(
            "keep {kept}, delete {deleted}: state {} KiB, pasted {} KiB, reply {} KiB",
            state / KIB,
            pasted / KIB,
            answer.len() / KIB
        );
        server.receive(&answer).expect("the server accepts it");
        largest = largest.max(answer.len());
    }
    assert!(largest < limits.max_frame_bytes, "{largest} bytes");
}
