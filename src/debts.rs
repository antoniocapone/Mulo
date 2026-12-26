//! Works out what we owe each requester.
//!
//! We owe a node what it did for us, except for what we have already done for
//! it. What it did for our friends counts too, as long as we owe those friends:
//! if we owe the laptop, and the laptop owes the pc, then the pc can use the
//! credit that the laptop has here.
//!
//! This only ever adds to what a node has earned with us. And whatever a friend
//! says, it can never give away more than we owe it.

use std::collections::{BTreeMap, BTreeSet};

use crate::net::NodeId;

/// How much work for a friend counts, compared to the same work for us.
const WORTH_OF_WORK_FOR_FRIENDS: f64 = 0.5;

/// Who owes work to whom, as far as we know.
#[derive(Debug, Default)]
pub struct Debts {
    /// What we owe each node, or what it owes us if this is negative.
    pub ours: BTreeMap<NodeId, f64>,
    /// What each of our friends owes to others.
    pub of_friends: BTreeMap<NodeId, BTreeMap<NodeId, f64>>,
}

impl Debts {
    /// What each of these nodes deserves, if they all want our machine now.
    pub fn split_among(&self, waiting: &BTreeSet<NodeId>) -> BTreeMap<NodeId, f64> {
        let we_owe = |node| self.ours.get(node).copied().unwrap_or_default().max(0.0);
        let mut deserved: BTreeMap<NodeId, f64> =
            waiting.iter().map(|node| (*node, we_owe(node))).collect();
        // What nodes have had from us without earning it here. If they have
        // earned it with a friend, then this is how much they have already used
        // of the friend's credit.
        let mut advances: BTreeMap<NodeId, f64> =
            self.ours.iter().map(|(node, credit)| (*node, (-credit).max(0.0))).collect();

        for (friend, debts) in &self.of_friends {
            let credit = we_owe(friend);
            let (mut left, mut claims) = (credit, BTreeMap::new());
            for (node, debt) in debts {
                let advance = advances.entry(*node).or_default();
                let used = debt.min(*advance).min(left);
                *advance -= used;
                left -= used;
                claims.insert(*node, debt.min(credit) - used);
            }
            claims.retain(|node, claim| waiting.contains(node) && *claim > 0.0);
            // If there is not enough for all, everyone gets a part.
            let part = (left / claims.values().sum::<f64>()).min(1.0);
            for (node, claim) in claims {
                *deserved.entry(node).or_default() += claim * part * WORTH_OF_WORK_FOR_FRIENDS;
            }
        }
        deserved
    }

    /// What all our friends together owe this node.
    pub fn of_friends_to(&self, node: NodeId) -> f64 {
        let debts = self.of_friends.values().filter_map(|debts| debts.get(&node));
        // The sum of nothing would be -0, which looks strange on the screen.
        debts.fold(0.0, |all, debt| all + debt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::round::tests::someone;

    const LAPTOP: u8 = 1;
    const PC: u8 = 2;
    const TABLET: u8 = 3;

    /// What everyone deserves if we owe this much to each node, and our friends
    /// owe this much to others.
    fn split(ours: &[(u8, f64)], of_friends: &[(u8, u8, f64)], waiting: &[u8]) -> Vec<f64> {
        let mut debts = Debts::default();
        debts.ours.extend(ours.iter().map(|(node, credit)| (someone(*node), *credit)));
        for (friend, other, debt) in of_friends {
            debts.of_friends.entry(someone(*friend)).or_default().insert(someone(*other), *debt);
        }
        let deserved = debts.split_among(&waiting.iter().copied().map(someone).collect());
        waiting.iter().map(|node| deserved[&someone(*node)]).collect()
    }

    #[test]
    fn work_for_a_friend_counts_half_as_much_as_work_for_us() {
        let ours = [(LAPTOP, 100.0), (TABLET, 100.0)];
        let deserved = split(&ours, &[(LAPTOP, PC, 100.0)], &[LAPTOP, PC, TABLET]);
        assert_eq!(deserved, [100.0, 50.0, 100.0]);
    }

    #[test]
    fn it_counts_for_as_much_as_we_owe_that_friend_and_no_more() {
        assert_eq!(split(&[(LAPTOP, 100.0)], &[(LAPTOP, PC, 9000.0)], &[PC]), [50.0]);
        for nothing in [0.0, -100.0] {
            assert_eq!(split(&[(LAPTOP, nothing)], &[(LAPTOP, PC, 9000.0)], &[PC]), [0.0]);
        }
    }

    #[test]
    fn a_friend_cannot_multiply_its_credit_by_inventing_nodes() {
        let invented: Vec<u8> = (10..60).collect();
        let debts: Vec<_> = invented.iter().map(|node| (LAPTOP, *node, 1e300)).collect();
        let deserved = split(&[(LAPTOP, 100.0)], &debts, &invented);
        let together: f64 = deserved.iter().sum();
        assert!((together - 50.0).abs() < 1e-6, "{together}");
    }

    #[test]
    fn the_credit_of_a_friend_is_used_only_once() {
        let of_friends = [(LAPTOP, PC, 100.0), (LAPTOP, TABLET, 100.0)];
        let after_the_pc_got =
            |work: f64| split(&[(LAPTOP, 100.0), (PC, -work)], &of_friends, &[PC, TABLET]);
        assert_eq!(after_the_pc_got(0.0), [25.0, 25.0]);
        assert_eq!(after_the_pc_got(100.0), [0.0, 0.0]);
        // It got more than that while nobody else wanted the machine.
        assert_eq!(after_the_pc_got(9000.0), [0.0, 0.0]);
    }

    #[test]
    fn what_a_node_got_from_us_is_taken_off_only_once() {
        let mac = 4;
        let ours = [(LAPTOP, 100.0), (TABLET, 100.0), (mac, -100.0)];
        let of_friends = [(LAPTOP, mac, 100.0), (TABLET, mac, 100.0)];
        assert_eq!(split(&ours, &of_friends, &[mac]), [50.0]);
    }

    /// Whatever the others say about each other, work for us counts in full.
    #[test]
    fn nobody_can_touch_what_a_node_has_earned_with_us() {
        let of_friends = [(PC, LAPTOP, 500.0), (LAPTOP, PC, 500.0), (TABLET, PC, 500.0)];
        let ours = [(LAPTOP, 100.0), (PC, -300.0), (TABLET, -300.0)];
        assert_eq!(split(&ours, &of_friends, &[LAPTOP]), [100.0]);
    }

    #[test]
    fn absurd_numbers_do_no_harm() {
        let of_friends = [(LAPTOP, PC, f64::INFINITY), (LAPTOP, TABLET, f64::MAX)];
        let deserved = split(&[(LAPTOP, 100.0)], &of_friends, &[PC, TABLET]);
        assert_eq!(deserved, [25.0, 25.0]);
    }
}
