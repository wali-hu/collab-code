use std::collections::{BTreeMap, HashMap};
use std::hash::{DefaultHasher, Hash, Hasher};

use crate::wire::Stretch;

/// Which characters of a document are deleted.
///
/// Every sync reply lists all deletions again, and only new ones cost time.
#[derive(Debug, Default)]
pub struct Deleted {
    /// For each client, the start and end of its deleted stretches. They never
    /// touch each other.
    by_client: HashMap<u64, BTreeMap<u32, u32>>,
}

impl Deleted {
    pub fn contains(&self, stretch: &Stretch) -> bool {
        self.by_client
            .get(&stretch.client)
            .and_then(|ends| ends.range(..=stretch.start).next_back())
            .is_some_and(|(_, &end)| end >= stretch.end)
    }

    /// Equal for copies in which the same characters are deleted.
    pub fn fingerprint(&self) -> u64 {
        let mut clients: Vec<_> = self.by_client.iter().collect();
        clients.sort_unstable();
        let mut hasher = DefaultHasher::new();
        clients.hash(&mut hasher);
        hasher.finish()
    }

    pub fn insert(&mut self, stretch: &Stretch) {
        let ends = self.by_client.entry(stretch.client).or_default();
        let (mut start, mut end) = (stretch.start, stretch.end);
        while let Some((&other_start, &other_end)) = ends.range(..=end).next_back() {
            if other_end < start {
                break;
            }
            ends.remove(&other_start);
            start = start.min(other_start);
            end = end.max(other_end);
        }
        ends.insert(start, end);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn stretches_behave_like_a_set_of_characters() {
        let mut rng = fastrand::Rng::with_seed(5);
        for _ in 0..500 {
            let mut deleted = Deleted::default();
            let mut expected = [false; 40];
            for _ in 0..20 {
                let start = rng.u32(..39);
                let end = rng.u32(start + 1..=40.min(start + 8));
                let stretch = Stretch {
                    client: 1,
                    start,
                    end,
                };
                let characters = start as usize..end as usize;
                let all = expected[characters.clone()].iter().all(|&d| d);
                assert_eq!(deleted.contains(&stretch), all);
                deleted.insert(&stretch);
                expected[characters].fill(true);
                assert!(deleted.contains(&stretch));
            }
            let stretches = expected.chunk_by(|a, b| a == b).filter(|c| c[0]).count();
            assert_eq!(deleted.by_client[&1].len(), stretches);
        }
    }
}
