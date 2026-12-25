//! Remembers what other nodes ask for, until our owner decides about it.
//!
//! Some want to connect, although our owner does not trust them. Others want to
//! bring libraries that our owner has not allowed. They can ask for as much as
//! they like, so only a few requests are remembered, and not forever.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::time::Duration;

use tokio::time::Instant;

pub struct Asking<T> {
    /// Each request, and when it was last made.
    requests: Mutex<BTreeMap<T, Instant>>,
    most: usize,
    /// Whoever does not repeat a request for this long has given up.
    time_to_give_up: Duration,
}

impl<T: Ord + Clone> Asking<T> {
    pub fn new(most: usize, time_to_give_up: Duration) -> Asking<T> {
        Asking { requests: Mutex::default(), most, time_to_give_up }
    }

    pub fn list(&self) -> BTreeSet<T> {
        let mut requests = self.requests.lock().unwrap();
        requests.retain(|_, last_time| last_time.elapsed() < self.time_to_give_up);
        requests.keys().cloned().collect()
    }

    /// Returns whether this is news for our owner.
    pub fn add(&self, request: T) -> bool {
        let known = self.list();
        let is_news = !known.contains(&request);
        if is_news && known.len() == self.most {
            return false;
        }
        self.requests.lock().unwrap().insert(request, Instant::now());
        is_news
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A_WHILE: Duration = Duration::from_secs(10);

    #[tokio::test(start_paused = true)]
    async fn whoever_keeps_asking_is_remembered_and_whoever_gives_up_is_not() {
        let asking = Asking::new(10, A_WHILE);
        assert!(asking.add("laptop") && asking.add("pc"));
        tokio::time::sleep(A_WHILE / 2).await;
        assert!(!asking.add("laptop"));
        tokio::time::sleep(A_WHILE / 2).await;
        assert_eq!(asking.list(), ["laptop"].into());
        assert!(asking.add("pc"));
    }

    #[test]
    fn a_crowd_cannot_fill_the_memory() {
        let asking = Asking::new(10, A_WHILE);
        let news = (0..100).filter(|number| asking.add(*number)).count();
        assert_eq!((news, asking.list().len()), (10, 10));
    }
}
