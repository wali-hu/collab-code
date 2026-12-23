//! Processing time for each session in each room (R36), and how many authors
//! it can still add to a room (R38).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use redis::aio::ConnectionManager;
use tokio::time::timeout;
use uuid::Uuid;

use crate::sessions::LIFETIME_SECONDS;

const BURST: Duration = Duration::from_secs(1);
/// Seconds of work per second.
const REFILL: f64 = 0.1;

/// Kept outside of the rooms, so that leaving and coming back does not help.
#[derive(Default)]
pub struct WorkBudgets {
    left: Mutex<HashMap<(Uuid, String), (Duration, Instant)>>,
}

fn refilled((left, since): (Duration, Instant), now: Instant) -> Duration {
    let gained = now.saturating_duration_since(since).mul_f64(REFILL);
    (left + gained).min(BURST)
}

impl WorkBudgets {
    pub fn left(&self, room: Uuid, session: &str) -> Duration {
        self.left_at(room, session, Instant::now())
    }

    pub fn spend(&self, room: Uuid, session: &str, work: Duration) {
        self.spend_at(room, session, work, Instant::now());
    }

    fn left_at(&self, room: Uuid, session: &str, now: Instant) -> Duration {
        let budgets = self.left.lock().unwrap();
        let budget = budgets.get(&(room, session.to_owned()));
        budget.map_or(BURST, |budget| refilled(*budget, now))
    }

    fn spend_at(&self, room: Uuid, session: &str, work: Duration, now: Instant) {
        let mut budgets = self.left.lock().unwrap();
        if budgets.len() >= 1024 && budgets.len().is_power_of_two() {
            budgets.retain(|_, budget| refilled(*budget, now) < BURST);
        }
        let budget = budgets
            .entry((room, session.to_owned()))
            .or_insert((BURST, now));
        *budget = (refilled(*budget, now).saturating_sub(work), now);
    }
}

pub const MAX_NEW_AUTHORS: i64 = 1_000;

/// Counts in Redis, so that the limit holds on all instances together.
pub struct AuthorBudgets {
    redis: ConnectionManager,
    prefix: String,
    /// Used while Redis does not answer.
    here: Mutex<HashMap<(Uuid, String), i64>>,
}

impl AuthorBudgets {
    pub fn new(redis: ConnectionManager, prefix: &str) -> Self {
        Self {
            redis,
            prefix: prefix.to_owned(),
            here: Mutex::default(),
        }
    }

    /// Adds `count` new authors. Returns false if that is too many.
    pub async fn take(&self, room: Uuid, session: &str, count: i64) -> bool {
        let here = self.count_here(room, session, count);
        let total = self
            .count(room, session, count)
            .await
            .unwrap_or(0)
            .max(here);
        if total > MAX_NEW_AUTHORS {
            self.give_back(room, session, count).await;
            return false;
        }
        true
    }

    /// Undoes [`AuthorBudgets::take`] for a frame that was not used.
    pub async fn give_back(&self, room: Uuid, session: &str, count: i64) {
        self.count_here(room, session, -count);
        self.count(room, session, -count).await;
    }

    fn count_here(&self, room: Uuid, session: &str, change: i64) -> i64 {
        let mut here = self.here.lock().unwrap();
        // The numbers in Redis are the real ones, so these can be dropped.
        if here.len() >= 100_000 {
            here.clear();
        }
        let count = here.entry((room, session.to_owned())).or_default();
        *count += change;
        *count
    }

    async fn count(&self, room: Uuid, session: &str, change: i64) -> Option<i64> {
        let key = format!("{}authors:{room}:{session}", self.prefix);
        let mut pipe = redis::pipe();
        pipe.atomic()
            .incr(&key, change)
            .expire(&key, LIFETIME_SECONDS)
            .ignore();
        let mut redis = self.redis.clone();
        // The room waits for this.
        let answer = pipe.query_async::<(i64,)>(&mut redis);
        match timeout(Duration::from_millis(300), answer).await {
            Ok(Ok((total,))) => Some(total),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_budgets_refill_slowly_and_belong_to_one_session_in_one_room() {
        let budgets = WorkBudgets::default();
        let (room, other) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let start = Instant::now();
        let left = |room, session, seconds| {
            budgets.left_at(room, session, start + Duration::from_secs(seconds))
        };
        budgets.spend_at(room, "a", 5 * BURST, start);
        assert_eq!(left(room, "a", 0), Duration::ZERO);
        assert_eq!(left(room, "a", 3), Duration::from_millis(300));
        assert_eq!(left(room, "a", 1_000), BURST);
        assert_eq!(left(room, "b", 0), BURST);
        assert_eq!(left(other, "a", 0), BURST);
    }
}
