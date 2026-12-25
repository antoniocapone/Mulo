//! Remembers the nodes that want to connect although our owner does not trust
//! them, so that our owner can decide.
//!
//! They trust us already, and they have proved who they are. But anyone can ask,
//! with as many keys as they like, so only a few are remembered.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::time::Duration;

use tokio::time::Instant;

use super::NodeId;

const MOST_NODES: usize = 10;
/// They ask again every few seconds. After this long, they have given up.
const TIME_TO_GIVE_UP: Duration = Duration::from_secs(15);

/// Each node, and when it last asked.
#[derive(Default)]
pub struct Asking(Mutex<BTreeMap<NodeId, Instant>>);

impl Asking {
    pub fn list(&self) -> BTreeSet<NodeId> {
        let mut nodes = self.0.lock().unwrap();
        nodes.retain(|_, last_time| last_time.elapsed() < TIME_TO_GIVE_UP);
        nodes.keys().copied().collect()
    }

    /// Returns whether this is news for our owner.
    pub fn add(&self, node: NodeId) -> bool {
        let known = self.list();
        let is_news = !known.contains(&node);
        if is_news && known.len() == MOST_NODES {
            return false;
        }
        self.0.lock().unwrap().insert(node, Instant::now());
        is_news
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::round::tests::someone;

    #[tokio::test(start_paused = true)]
    async fn whoever_keeps_asking_is_remembered_and_whoever_gives_up_is_not() {
        let asking = Asking::default();
        assert!(asking.add(someone(1)) && asking.add(someone(2)));
        tokio::time::sleep(TIME_TO_GIVE_UP / 2).await;
        assert!(!asking.add(someone(1)));
        tokio::time::sleep(TIME_TO_GIVE_UP / 2).await;
        assert_eq!(asking.list(), [someone(1)].into());
        assert!(asking.add(someone(2)));
    }

    #[test]
    fn a_crowd_cannot_fill_the_memory() {
        let asking = Asking::default();
        let news = (0..100).filter(|number| asking.add(someone(*number))).count();
        assert_eq!((news, asking.list().len()), (MOST_NODES, MOST_NODES));
    }
}
