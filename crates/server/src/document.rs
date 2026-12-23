//! Builds documents from what is saved. Everything here can take a while and
//! must run on a thread for blocking work.

use std::cell::Cell;
use std::time::{Duration, Instant};

use collab_core::{Clock, Frame, SyncEngine};

use crate::store::Saved;

thread_local! {
    /// When the current piece of work began.
    static START: Cell<(Duration, Instant)> = Cell::new((work_time(), Instant::now()));
}

/// Time that this thread has spent computing.
fn work_time() -> Duration {
    let time = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
    Duration::new(time.tv_sec.unsigned_abs(), time.tv_nsec as u32)
}

/// Runs `work` and returns how long it computed. Waiting for a busy machine
/// does not count, so other people's work cannot use up a budget.
pub fn measure<T>(work: impl FnOnce() -> T) -> (T, Duration) {
    let start = work_time();
    START.set((start, Instant::now()));
    let result = work();
    (result, work_time().saturating_sub(start))
}

/// Milliseconds since [`measure`] began. Decides when to give up a frame. The
/// others in the room have to wait in the meantime, even if the machine is busy
/// with something else, so real time counts by half.
struct WorkClock;

impl Clock for WorkClock {
    fn now(&self) -> u64 {
        let (work, real) = START.get();
        let work = work_time().saturating_sub(work);
        work.max(real.elapsed() / 2).as_millis() as u64
    }
}

fn empty() -> SyncEngine {
    SyncEngine::new(fastrand::u64(..1 << 53), std::sync::Arc::new(WorkClock))
}

pub fn load(saved: &Saved) -> SyncEngine {
    let mut engine = empty();
    let updates = saved.updates.iter().map(|(_, update)| update);
    for update in saved.state.iter().chain(updates) {
        // Later updates can still be fine, and nothing is deleted.
        if let Err(error) = engine.apply_accepted(update) {
            tracing::error!(%error, "a saved update cannot be read");
        }
    }
    // An update can be saved before one that it builds on. The engine keeps a
    // limited number of those, so go on for as long as it helps.
    let mut missing = usize::MAX;
    loop {
        let left: Vec<_> = saved
            .updates
            .iter()
            .filter(|(_, update)| !contains(&engine, update))
            .collect();
        if left.is_empty() || left.len() >= missing {
            return engine;
        }
        missing = left.len();
        for (_, update) in left {
            let _ = engine.apply_accepted(update);
        }
    }
}

fn contains(engine: &SyncEngine, update: &[u8]) -> bool {
    engine.contains(update).unwrap_or(false)
}

/// The whole document as one update.
fn state(engine: &mut SyncEngine) -> Option<Vec<u8>> {
    let everything = Frame::SyncRequest {
        state_vector: vec![0],
    };
    let reply = engine.receive(&everything.encode()).ok()?.reply?;
    match Frame::decode(&reply, usize::MAX) {
        Ok(Frame::SyncReply { update, .. }) => Some(update),
        _ => None,
    }
}

/// Merges everything that is saved. Returns the new state and the IDs of the
/// updates in it, or `None` if there is nothing to do.
pub fn compact(saved: &Saved) -> Option<(Vec<u8>, Vec<i64>)> {
    let mut engine = load(saved);
    let state = state(&mut engine)?;
    // The updates are going to be deleted, so look at the result itself.
    let mut copy = empty();
    let readable = copy.apply_accepted(&state).is_ok() && copy.text() == engine.text();
    if !readable || saved.state.iter().any(|old| !contains(&copy, old)) {
        tracing::error!("the compacted state differs from the document");
        return None;
    }
    let merged: Vec<i64> = saved
        .updates
        .iter()
        .filter(|(_, update)| contains(&copy, update))
        .map(|(id, _)| *id)
        .collect();
    (!merged.is_empty()).then_some((state, merged))
}

#[cfg(test)]
mod tests {
    use collab_core::TextEdit;

    use super::*;

    fn append(engine: &mut SyncEngine, insert: &str) -> Vec<u8> {
        let end = engine.text().len() as u32;
        let insert = insert.to_owned();
        engine
            .local_edit(&[TextEdit {
                from: end,
                to: end,
                insert,
            }])
            .unwrap()
    }

    #[test]
    fn an_update_that_waits_for_another_one_is_kept() {
        let mut author = empty();
        let first = append(&mut author, "a");
        let second = append(&mut author, "b");
        let third = append(&mut author, "c");

        let mut saved = Saved {
            state: None,
            updates: vec![(1, first), (3, third.clone())],
        };
        let (state, merged) = compact(&saved).unwrap();
        assert_eq!(merged, [1]);
        // The missing one was committed later.
        saved = Saved {
            state: Some(state),
            updates: vec![(3, third), (2, second)],
        };
        assert_eq!(load(&saved).text(), "abc");
        let (state, merged) = compact(&saved).unwrap();
        assert_eq!(merged, [3, 2]);
        let saved = Saved {
            state: Some(state),
            updates: vec![],
        };
        assert_eq!(load(&saved).text(), "abc");
        assert!(compact(&saved).is_none());
    }

    #[test]
    fn an_unreadable_update_is_kept() {
        let update = append(&mut empty(), "a");
        let saved = Saved {
            state: None,
            updates: vec![(1, b"garbage".to_vec()), (2, update)],
        };
        assert_eq!(load(&saved).text(), "a");
        assert_eq!(compact(&saved).unwrap().1, [2]);
    }
}
