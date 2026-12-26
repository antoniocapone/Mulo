//! Shares this machine in proportion to what we owe each requester.
//!
//! Picture a road along which requesters move while they use the machine. The
//! more we owe a requester, the more slowly it moves. The next turn goes to
//! whoever is furthest behind. This way they all advance together, and those
//! that move slowly get to use the machine more.

use std::collections::{BTreeMap, HashMap};

use crate::net::NodeId;

/// Counts for everyone, on top of their part of what we owe. Without it,
/// newcomers would wait forever, because we owe them nothing yet.
const NEWCOMER_WEIGHT: f64 = 0.05;

/// The part of the machine that each requester gets when all of them want it.
/// `debts` says how much work we owe them, as `debts.rs` works it out.
pub fn shares(debts: &BTreeMap<NodeId, f64>) -> BTreeMap<NodeId, f64> {
    let total: f64 = debts.values().sum();
    let part_of_debt = |debt: f64| if total > 0.0 { debt / total } else { 0.0 };
    let weights = debts.values().map(|debt| part_of_debt(*debt) + NEWCOMER_WEIGHT);
    let sum: f64 = weights.clone().sum();
    debts.keys().copied().zip(weights.map(|weight| weight / sum)).collect()
}

/// How far each requester has come.
#[derive(Default)]
pub struct Road {
    positions: HashMap<NodeId, f64>,
    /// Where the last one to get a turn was.
    last_turn: f64,
}

impl Road {
    /// Lets a requester in, or back in after it stayed away. Nobody can save
    /// up turns by staying away, so it cannot be behind the last turn.
    pub fn enter(&mut self, requester: NodeId) {
        let position = self.positions.entry(requester).or_default();
        *position = position.max(self.last_turn);
    }

    /// Moves a requester that has used the machine for this much work. The
    /// larger its share, the less it moves.
    pub fn advance(&mut self, requester: NodeId, work: f64, share: f64) {
        *self.positions.entry(requester).or_default() += work / share;
    }

    pub fn position(&self, requester: NodeId) -> f64 {
        self.positions.get(&requester).copied().unwrap_or_default()
    }

    /// Takes note that this requester got a turn.
    pub fn give_turn(&mut self, requester: NodeId) {
        self.last_turn = self.last_turn.max(self.position(requester));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::round::tests::someone;

    /// Gives out turns of one credit each to requesters that always want more.
    /// Returns how many each of them got.
    fn serve(debts: &[f64], turns: usize) -> Vec<usize> {
        let nodes: Vec<NodeId> = (0..debts.len() as u8).map(someone).collect();
        let mut debts: BTreeMap<NodeId, f64> =
            nodes.iter().copied().zip(debts.iter().copied()).collect();
        let mut road = Road::default();
        nodes.iter().for_each(|node| road.enter(*node));

        let mut served = vec![0; nodes.len()];
        for _ in 0..turns {
            let position = |index: &usize| road.position(nodes[*index]);
            let next = (0..nodes.len()).min_by(|a, b| position(a).total_cmp(&position(b))).unwrap();
            let share = shares(&debts)[&nodes[next]];
            road.give_turn(nodes[next]);
            road.advance(nodes[next], 1.0, share);
            *debts.get_mut(&nodes[next]).unwrap() -= 1.0_f64.min(debts[&nodes[next]]);
            served[next] += 1;
        }
        served
    }

    #[test]
    fn whoever_did_three_times_as_much_gets_three_times_as_much() {
        let served = serve(&[300.0, 100.0], 100);
        assert!((70..=75).contains(&served[0]), "{served:?}");
    }

    #[test]
    fn a_newcomer_is_served_even_when_others_have_more_credit() {
        let served = serve(&[300.0, 100.0, 0.0], 40);
        assert!((1..=3).contains(&served[2]), "{served:?}");
    }

    #[test]
    fn once_debts_are_paid_back_everyone_is_equal() {
        let served = serve(&[30.0, 0.0, 0.0], 3000);
        assert!(served.iter().all(|turns| (980..=1030).contains(turns)), "{served:?}");
    }

    #[test]
    fn staying_away_saves_up_nothing() {
        let (regular, visitor) = (someone(1), someone(2));
        let mut road = Road::default();
        road.enter(regular);
        for _ in 0..100 {
            road.give_turn(regular);
            road.advance(regular, 1.0, 0.5);
        }
        road.enter(visitor);
        let distance = road.position(regular) - road.position(visitor);
        assert_eq!(distance, 2.0, "the visitor is next, but only for one turn");
    }
}
