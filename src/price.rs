//! What the units of a job are worth to the workers that do them.
//!
//! One credit is the work of a billion multiplications.

/// Finds out what a unit is worth, from how much work the others took.
///
/// They are all worth the same, whoever does them, so being slow does not pay.
#[derive(Default)]
pub struct Price {
    // Both are kept in order.
    on_our_machine: Vec<f64>,
    elsewhere: Vec<f64>,
}

impl Price {
    /// Takes note of how much work a unit took.
    pub fn learn(&mut self, work: f64, on_our_machine: bool) {
        let known = if on_our_machine { &mut self.on_our_machine } else { &mut self.elsewhere };
        let place = known.partition_point(|other| *other < work);
        known.insert(place, work);
    }

    /// The middle one of the measures so far. Workers say by themselves how
    /// fast they are, so if we have measures of our own only those count.
    pub fn now(&self) -> f64 {
        let ours = &self.on_our_machine;
        let known = if ours.is_empty() { &self.elsewhere } else { ours };
        known.get(known.len().saturating_sub(1) / 2).copied().unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn being_slow_does_not_pay() {
        let mut price = Price::default();
        for work in [100.0, 104.0, 97.0, 900.0, 101.0] {
            price.learn(work, false);
        }
        assert_eq!(price.now(), 101.0);
    }

    #[test]
    fn our_own_measure_counts_more_than_what_others_say() {
        let mut price = Price::default();
        assert_eq!(price.now(), 0.0);
        for _ in 0..10 {
            price.learn(1_000_000.0, false);
        }
        price.learn(100.0, true);
        assert_eq!(price.now(), 100.0);
    }
}
