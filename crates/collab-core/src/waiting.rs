use std::collections::{BTreeMap, HashMap};

use crate::wire::Contents;

/// Most blocks, deleted ranges and dependencies that may wait at one time.
const MAX_PARTS: usize = 10_000;
/// Most bytes that may wait at one time.
const MAX_BYTES: usize = 4 * 1024 * 1024;

/// Accepted updates that build on edits which have not arrived yet. Updates from
/// a client never wait here: the client is asked for what is missing instead.
///
/// yrs could hold these itself, but it stores them inside the document. There,
/// a hostile update can hide text from the size limits, leave edits out of sync
/// replies and overflow the stack. So yrs only gets updates it can apply.
///
/// The space is limited. When it is used up, everything in it is dropped. That
/// is safe because the state vector never claims these edits, so the next sync
/// brings them again.
#[derive(Debug, Default)]
pub struct Waiting {
    updates: HashMap<u64, Entry>,
    /// For each client, the updates that wait until its clock reaches a value.
    by_client: HashMap<u64, BTreeMap<u32, Vec<u64>>>,
    next_key: u64,
    parts: usize,
    bytes: usize,
}

#[derive(Debug)]
struct Entry {
    update: Vec<u8>,
    contents: Contents,
    /// Number of clients that this update still waits for.
    missing: usize,
}

impl Waiting {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Keeps an update until every client in `missing` has reached its clock.
    pub fn add(&mut self, update: &[u8], contents: Contents, missing: &[(u64, u32)]) {
        let parts = parts(&contents);
        if parts > MAX_PARTS || update.len() > MAX_BYTES {
            return;
        }
        if self.parts + parts > MAX_PARTS || self.bytes + update.len() > MAX_BYTES {
            self.clear();
        }
        let key = self.next_key;
        self.next_key += 1;
        self.parts += parts;
        self.bytes += update.len();
        for &(client, clock) in missing {
            let clocks = self.by_client.entry(client).or_default();
            clocks.entry(clock).or_default().push(key);
        }
        let entry = Entry {
            update: update.to_vec(),
            contents,
            missing: missing.len(),
        };
        self.updates.insert(key, entry);
    }

    /// Takes out all updates that can be applied after an update with these
    /// contents, directly or through each other, in a working order.
    pub fn take_ready_after(&mut self, contents: &Contents) -> Vec<(Vec<u8>, Contents)> {
        let mut ready: Vec<(Vec<u8>, Contents)> = Vec::new();
        if self.updates.is_empty() {
            return ready;
        }
        let mut reached: Vec<(u64, u32)> = contents.reaches.iter().map(|(&c, &n)| (c, n)).collect();
        while let Some((client, clock)) = reached.pop() {
            for key in self.take_waiting_for(client, clock) {
                let Some(entry) = self.updates.get_mut(&key) else {
                    continue;
                };
                entry.missing -= 1;
                if entry.missing > 0 {
                    continue;
                }
                if let Some(entry) = self.updates.remove(&key) {
                    self.parts -= parts(&entry.contents);
                    self.bytes -= entry.update.len();
                    reached.extend(entry.contents.reaches.iter().map(|(&c, &n)| (c, n)));
                    ready.push((entry.update, entry.contents));
                }
            }
        }
        ready
    }

    fn take_waiting_for(&mut self, client: u64, clock: u32) -> Vec<u64> {
        let Some(clocks) = self.by_client.get_mut(&client) else {
            return Vec::new();
        };
        let mut keys = Vec::new();
        while let Some(first) = clocks.first_entry().filter(|e| *e.key() <= clock) {
            keys.extend(first.remove());
        }
        if clocks.is_empty() {
            self.by_client.remove(&client);
        }
        keys
    }
}

fn parts(contents: &Contents) -> usize {
    contents.blocks + contents.deletions.len() + contents.needs.len()
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    fn contents(needs: &[(u64, u32)], reaches: (u64, u32), blocks: usize) -> Contents {
        Contents {
            reaches: HashMap::from([reaches]),
            needs: needs.iter().copied().collect(),
            blocks,
            deletions: Vec::new(),
            deleted_blocks: Vec::new(),
        }
    }

    fn add(waiting: &mut Waiting, name: &[u8], needs: &[(u64, u32)], reaches: (u64, u32)) {
        waiting.add(name, contents(needs, reaches, 1), needs);
    }

    fn take(waiting: &mut Waiting, reaches: (u64, u32)) -> Vec<Vec<u8>> {
        let ready = waiting.take_ready_after(&contents(&[], reaches, 1));
        ready.into_iter().map(|(update, _)| update).collect()
    }

    #[test]
    fn updates_come_out_once_everything_they_need_is_there() {
        let mut waiting = Waiting::default();
        add(&mut waiting, b"last", &[(1, 5), (3, 1)], (4, 1));
        add(&mut waiting, b"second", &[(1, 5), (2, 2)], (3, 1));
        assert!(take(&mut waiting, (1, 4)).is_empty());
        assert!(take(&mut waiting, (1, 5)).is_empty());
        assert_eq!(take(&mut waiting, (2, 9)), [&b"second"[..], b"last"]);
        assert!(waiting.updates.is_empty() && waiting.by_client.is_empty());
        assert_eq!((waiting.parts, waiting.bytes), (0, 0));
    }

    #[test]
    fn the_space_is_limited() {
        let mut waiting = Waiting::default();
        for i in 0..100_000 {
            add(&mut waiting, b"small", &[(1, i + 1)], (2, i));
            assert!(waiting.parts <= MAX_PARTS && waiting.updates.len() <= MAX_PARTS);
        }
        let large = vec![0; 1024 * 1024];
        for i in 0..20 {
            add(&mut waiting, &large, &[(1, i + 1)], (2, i));
            assert!(waiting.bytes <= MAX_BYTES);
        }
        // An update that can never fit does not push out the others.
        waiting.add(b"many", contents(&[(1, 1)], (2, 1), MAX_PARTS), &[(1, 1)]);
        assert!(!waiting.updates.is_empty());
    }
}
