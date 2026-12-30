//! Finds out who has left, when two machines lose sight of each other.
//!
//! If this computer was asleep, or reaches the other one from another address than before,
//! it was us: somebody has closed the lid, or has taken it to another place. Otherwise the
//! other one is switched off, or has lost its network. Finding out sends nothing to anyone.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Mutex;
use std::time::Duration;

use rustix::time::{ClockId, clock_gettime};
use tokio::time::Instant;

use super::NodeId;

/// Reading two clocks takes a moment, and even longer if the computer is very busy.
const SHORTEST_SLEEP: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct Presence(Mutex<State>);

#[derive(Default)]
struct State {
    /// How long this computer had slept when we last looked. Missing until we do.
    asleep: Option<Duration>,
    /// When we last noticed that it had slept.
    slept_at: Option<Instant>,
    ways: BTreeMap<NodeId, Way>,
}

/// How this computer reaches another one.
#[derive(Default)]
struct Way {
    theirs: Vec<SocketAddr>,
    /// Our own address towards each of theirs. It is missing if there is no way.
    ours: Vec<Option<IpAddr>>,
    /// When we last noticed that ours had changed.
    changed_at: Option<Instant>,
}

impl Presence {
    /// Compares this computer with how it was the last time. To be called every few seconds,
    /// with the addresses of another node that are known at the moment.
    pub fn look(&self, other: NodeId, addresses: Vec<SocketAddr>) {
        let mut state = self.0.lock().unwrap();
        state.look_at_the_clocks(time_asleep());
        state.look_for_the_way(other, addresses, our_address_towards);
    }

    /// Whether this computer has been awake and in the same place since then, as far as it
    /// matters for another node.
    pub fn was_here_since(&self, time: Instant, other: NodeId) -> bool {
        let state = self.0.lock().unwrap();
        let changed_at = state.ways.get(&other).and_then(|way| way.changed_at);
        [state.slept_at, changed_at].into_iter().flatten().all(|left_at| left_at < time)
    }
}

impl State {
    fn look_at_the_clocks(&mut self, asleep: Duration) {
        let before = self.asleep.replace(asleep).unwrap_or(asleep);
        if asleep >= before + SHORTEST_SLEEP {
            self.slept_at = Some(Instant::now());
        }
    }

    fn look_for_the_way(
        &mut self,
        other: NodeId,
        theirs: Vec<SocketAddr>,
        ours_towards: impl Fn(SocketAddr) -> Option<IpAddr>,
    ) {
        let look =
            |theirs: &[SocketAddr]| theirs.iter().map(|other| ours_towards(*other)).collect();
        let way = self.ways.entry(other).or_default();
        let ours: Vec<_> = look(&way.theirs);
        if ours != way.ours {
            (way.ours, way.changed_at) = (ours, Some(Instant::now()));
        }
        // One that has left no longer says where it is, so we remember it. And if it has
        // other addresses now, this says nothing about us.
        if !theirs.is_empty() && theirs != way.theirs {
            (way.ours, way.theirs) = (look(&theirs), theirs);
        }
    }
}

/// How long this computer has slept since it was switched on. One of its clocks goes on in
/// the meantime, and the other does not.
fn time_asleep() -> Duration {
    let read = |clock| Duration::try_from(clock_gettime(clock)).unwrap_or_default();
    read(ClockId::Boottime).saturating_sub(read(ClockId::Monotonic))
}

/// From which address this computer would speak to another one, if there is a way.
fn our_address_towards(other: SocketAddr) -> Option<IpAddr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    // With UDP this only chooses the way. Nothing travels.
    socket.connect(other).ok()?;
    Some(socket.local_addr().ok()?.ip())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::round::tests::someone;

    const SECOND: Duration = Duration::from_secs(1);
    const AT_HOME: Option<IpAddr> = Some(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 7)));
    const ELSEWHERE: Option<IpAddr> = Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 3)));

    fn pc() -> Vec<SocketAddr> {
        vec!["192.168.1.20:47600".parse().unwrap()]
    }

    /// What this computer finds, one second after the other: how long it has slept, where
    /// the pc says that it is, and our own address towards it. Returns whether we were here
    /// all the time.
    fn was_here(looks: &[(u32, Vec<SocketAddr>, Option<IpAddr>)]) -> bool {
        let (presence, start) = (Presence::default(), Instant::now());
        for (asleep, theirs, ours) in looks {
            let mut state = presence.0.lock().unwrap();
            state.look_at_the_clocks(*asleep * SECOND);
            state.look_for_the_way(someone(1), theirs.clone(), |_| *ours);
        }
        presence.was_here_since(start, someone(1))
    }

    #[test]
    fn whoever_has_slept_or_moved_was_not_here() {
        let quiet = (3600, pc(), AT_HOME);
        assert!(was_here(&[quiet.clone(), quiet.clone()]));
        assert!(!was_here(&[quiet.clone(), (3700, pc(), AT_HOME)]), "it has slept");
        assert!(!was_here(&[quiet.clone(), (3600, pc(), None)]), "it has no network");
        assert!(!was_here(&[quiet.clone(), (3600, pc(), ELSEWHERE)]), "it is in another network");
        // It is back, but it was away.
        assert!(!was_here(&[quiet.clone(), (3600, pc(), None), quiet]));
    }

    #[test]
    fn another_machine_that_disappears_does_not_mean_that_we_have_left() {
        let quiet = (0, pc(), AT_HOME);
        assert!(was_here(&[quiet.clone(), (0, Vec::new(), AT_HOME)]));
        // It is still where it was, even if it says nothing any more.
        assert!(!was_here(&[quiet.clone(), (0, Vec::new(), AT_HOME), (0, Vec::new(), None)]));
        let moved = vec!["10.0.0.9:47600".parse().unwrap()];
        assert!(was_here(&[quiet, (0, moved, AT_HOME)]));
    }

    #[test]
    fn what_happened_before_does_not_count() {
        let presence = Presence::default();
        presence.look(someone(1), vec!["127.0.0.1:47600".parse().unwrap()]);
        presence.0.lock().unwrap().slept_at = Some(Instant::now());
        let later = Instant::now() + SECOND;
        assert!(presence.was_here_since(later, someone(1)));
        assert!(!presence.was_here_since(later - 2 * SECOND, someone(1)));
        // This is the real address, and it stays the same.
        presence.0.lock().unwrap().slept_at = None;
        presence.look(someone(1), Vec::new());
        assert!(presence.was_here_since(later - 2 * SECOND, someone(1)));
    }
}
