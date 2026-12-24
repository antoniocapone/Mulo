//! Pays the workers of a job: what a unit is worth, and the receipt for it.
//!
//! One credit is the work of a billion multiplications. The debt itself is
//! written in the ledger of the requester. The receipt lets the worker prove,
//! to anyone and at any time, that the work was accepted.

use anyhow::{Context, Result, ensure};
use iroh::{SecretKey, Signature};
use serde::{Deserialize, Serialize};

use crate::job::WorkUnit;
use crate::net::NodeId;

/// Finds out what the units of a job are worth, from how much work they take.
///
/// They are all worth the same, whoever does them, so being slow does not pay.
#[derive(Default)]
pub struct Price {
    // Both are kept in order.
    on_our_machine: Vec<f64>,
    elsewhere: Vec<f64>,
}

/// What a requester says about a unit that a worker did for it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Receipt {
    pub requester: NodeId,
    pub worker: NodeId,
    pub job: String,
    pub round: u32,
    pub unit: u32,
    pub credits: f64,
    pub date: String,
}

/// A receipt, and the proof of who wrote it. The text is kept exactly as it was
/// signed, because the smallest change would make the signature invalid.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignedReceipt {
    pub text: String,
    pub signature: Signature,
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

impl Receipt {
    pub fn new(requester: NodeId, worker: NodeId, unit: &WorkUnit, credits: f64) -> Receipt {
        Receipt {
            requester,
            worker,
            job: unit.job.clone(),
            round: unit.round,
            unit: unit.unit,
            credits,
            date: chrono::Utc::now().to_rfc3339(),
        }
    }

    pub fn sign(&self, key: &SecretKey) -> Result<SignedReceipt> {
        let text = serde_json::to_string(self)?;
        Ok(SignedReceipt { signature: key.sign(text.as_bytes()), text })
    }

    /// Whether this receipt is about this unit, and between these two nodes.
    pub fn is_for(&self, requester: NodeId, worker: NodeId, unit: &WorkUnit) -> bool {
        (self.requester, self.worker) == (requester, worker)
            && (&self.job, self.round, self.unit) == (&unit.job, unit.round, unit.unit)
    }
}

impl SignedReceipt {
    /// Returns what the receipt says, if the requester it names has signed it.
    pub fn read(&self) -> Result<Receipt> {
        let receipt: Receipt =
            serde_json::from_str(&self.text).context("the receipt makes no sense")?;
        receipt
            .requester
            .verify(self.text.as_bytes(), &self.signature)
            .context("the receipt has a wrong signature")?;
        ensure!(receipt.credits.is_finite() && receipt.credits >= 0.0, "it makes no sense");
        Ok(receipt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::round::tests::{someone, unit};

    fn receipt_signed_by(number: u8) -> SignedReceipt {
        let receipt = Receipt::new(someone(1), someone(2), &unit(7), 1000.0);
        receipt.sign(&SecretKey::from_bytes(&[number; 32])).unwrap()
    }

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

    #[test]
    fn a_receipt_proves_who_signed_it_and_for_what() {
        let receipt = receipt_signed_by(1).read().unwrap();
        assert_eq!(receipt.credits, 1000.0);
        assert!(receipt.is_for(someone(1), someone(2), &unit(7)));
        assert!(!receipt.is_for(someone(1), someone(3), &unit(7)));
        assert!(!receipt.is_for(someone(1), someone(2), &unit(8)));
    }

    #[test]
    fn a_receipt_that_was_changed_or_signed_by_others_is_refused() {
        let mut changed = receipt_signed_by(1);
        changed.text = changed.text.replace("1000", "9000");
        assert!(changed.read().is_err());
        assert!(receipt_signed_by(3).read().is_err());
    }
}
