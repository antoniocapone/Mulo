//! What a requester says about the work that others did for it.
//!
//! Whoever signs a receipt admits a debt, so nobody gains anything by signing
//! too many. To sign fewer, or to change them later, is what others have to
//! notice. So the receipts of a requester are a chain: each has a number, and
//! the hash of the one before. If one is missing or has changed, those that
//! come after no longer fit.
//!
//! A requester that comes back from a backup has lost its latest receipts, but
//! others may have read them. So it goes on with totals, which do not have to
//! fit, and which cannot take back what others know already.

use anyhow::{Context, Result, ensure};
use iroh::{SecretKey, Signature};
use serde::{Deserialize, Serialize};

use crate::net::NodeId;

/// Our friends read this too, so it does not say what the work was about, nor
/// at what time of the day it was done.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Receipt {
    /// The receipts of a requester are numbered from 1. Only a total can leave
    /// some numbers out.
    pub number: u32,
    /// The hash of the one before, or nothing in the first.
    pub previous: String,
    pub requester: NodeId,
    pub worker: NodeId,
    /// Negative if the worker gave a wrong result: this takes back what the
    /// requester owed it until then.
    pub credits: f64,
    /// Whether these are all the credits that the worker has ever got from the
    /// requester, and not some more. The oldest receipts do not say it.
    #[serde(default)]
    pub is_total: bool,
    /// Such as `2026-12-26`.
    pub date: String,
}

/// A receipt, and the proof of who wrote it. The text is kept exactly as it was
/// signed, because the smallest change would make the signature invalid.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignedReceipt {
    pub text: String,
    pub signature: Signature,
}

/// How far the receipts of a requester go, as far as we know. This is all that
/// is needed to recognise the next one.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Chain {
    /// The number of the last one.
    pub length: u32,
    /// The hash of the last one, or nothing if there is none.
    pub hash: String,
}

impl Chain {
    /// Signs the next receipt.
    pub fn sign_next(
        &mut self,
        key: &SecretKey,
        worker: NodeId,
        credits: f64,
    ) -> Result<SignedReceipt> {
        let receipt = self.next(key.public(), worker, credits);
        self.sign(key, &receipt)
    }

    /// Signs a total, because the receipts that came next were lost.
    pub fn sign_total(
        &mut self,
        key: &SecretKey,
        worker: NodeId,
        credits: f64,
    ) -> Result<SignedReceipt> {
        // Nobody knows how many were lost, but this number has to be higher than
        // theirs. There have surely been fewer than seconds since 1970.
        let now = u32::try_from(chrono::Utc::now().timestamp()).unwrap_or_default();
        let next = self.next(key.public(), worker, credits);
        self.sign(key, &Receipt { number: now.max(next.number), is_total: true, ..next })
    }

    fn next(&self, requester: NodeId, worker: NodeId, credits: f64) -> Receipt {
        Receipt {
            number: self.length + 1,
            previous: self.hash.clone(),
            requester,
            worker,
            credits,
            is_total: false,
            date: chrono::Utc::now().date_naive().to_string(),
        }
    }

    fn sign(&mut self, key: &SecretKey, receipt: &Receipt) -> Result<SignedReceipt> {
        let text = serde_json::to_string(receipt)?;
        *self = Chain { length: receipt.number, hash: hash_of(&text) };
        Ok(SignedReceipt { signature: key.sign(text.as_bytes()), text })
    }

    /// Reads a receipt that another node shows us as its next one. Returns
    /// nothing if we know it already, and fails if it does not fit.
    pub fn read_next(
        &mut self,
        requester: NodeId,
        signed: &SignedReceipt,
    ) -> Result<Option<Receipt>> {
        let (receipt, hash) = (signed.read()?, hash_of(&signed.text));
        let (number, length) = (receipt.number, self.length);
        ensure!(receipt.requester == requester, "number {number} is of another node");
        if number <= length {
            ensure!(number < length || hash == self.hash, "number {number} has changed");
            return Ok(None);
        }
        if !receipt.is_total {
            ensure!(number - 1 == length, "number {} is missing", length + 1);
            ensure!(receipt.previous == self.hash, "number {length} has changed");
        }
        *self = Chain { length: number, hash };
        Ok(Some(receipt))
    }
}

impl SignedReceipt {
    /// Returns what the receipt says, if the requester it names has signed it.
    fn read(&self) -> Result<Receipt> {
        let receipt: Receipt =
            serde_json::from_str(&self.text).ok().context("one of them cannot be read")?;
        receipt
            .requester
            .verify(self.text.as_bytes(), &self.signature)
            .with_context(|| format!("number {} has a wrong signature", receipt.number))?;
        Ok(receipt)
    }
}

fn hash_of(text: &str) -> String {
    blake3::hash(text.as_bytes()).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::round::tests::{key_of, someone};

    /// Three receipts that number 1 signs for number 2.
    fn three_receipts() -> Vec<SignedReceipt> {
        let mut chain = Chain::default();
        let mut sign = |credits| chain.sign_next(&key_of(1), someone(2), credits).unwrap();
        vec![sign(100.0), sign(200.0), sign(300.0)]
    }

    /// Reads the receipts of number 1, and returns the credits in them.
    fn read(chain: &mut Chain, receipts: &[SignedReceipt]) -> Result<Vec<f64>, String> {
        let receipts = receipts.iter().filter_map(|signed| {
            chain.read_next(someone(1), signed).map_err(|error| error.to_string()).transpose()
        });
        receipts.map(|receipt| receipt.map(|receipt| receipt.credits)).collect()
    }

    #[test]
    fn receipts_can_be_read_a_few_at_a_time_and_none_counts_twice() {
        let (mut chain, receipts) = (Chain::default(), three_receipts());
        assert_eq!(read(&mut chain, &receipts[..2]).unwrap(), [100.0, 200.0]);
        assert_eq!(read(&mut chain, &receipts).unwrap(), [300.0]);
        assert!(read(&mut chain, &receipts).unwrap().is_empty());
    }

    #[test]
    fn whoever_leaves_out_a_receipt_leaves_a_gap() {
        let [first, _, third] = three_receipts().try_into().unwrap();
        let error = read(&mut Chain::default(), &[first, third]).unwrap_err();
        assert_eq!(error, "number 2 is missing");
    }

    #[test]
    fn a_receipt_cannot_change_once_someone_has_read_it() {
        let mut chain = Chain::default();
        read(&mut chain, &three_receipts()[..2]).unwrap();
        // The same requester begins again, and says that it got less.
        let mut another = Chain::default();
        let mut sign = |credits| another.sign_next(&key_of(1), someone(2), credits).unwrap();
        let changed = [sign(100.0), sign(1.0), sign(300.0)];
        for shown in [&changed[1..2], &changed[2..]] {
            let error = read(&mut chain.clone(), shown).unwrap_err();
            assert_eq!(error, "number 2 has changed");
        }
    }

    /// Number 2 and 3 were lost, but someone has read them.
    #[test]
    fn whoever_has_lost_some_receipts_goes_on_with_totals() {
        let (mut chain, receipts) = (Chain::default(), three_receipts());
        read(&mut chain, &receipts).unwrap();
        let mut restored = Chain::default();
        read(&mut restored, &receipts[..1]).unwrap();
        let mut newcomer = restored.clone();

        let (key, worker) = (key_of(1), someone(2));
        let mut shown = [100.0, 50.0].map(|all| restored.sign_total(&key, worker, all).unwrap());
        assert_eq!(read(&mut chain, &shown).unwrap(), [100.0, 50.0]);
        assert_eq!(read(&mut newcomer, &shown).unwrap(), [100.0, 50.0]);
        assert_eq!((&chain, &newcomer), (&restored, &restored));

        // Now they have to fit again.
        shown[0] = restored.sign_next(&key, worker, 7.0).unwrap();
        assert_eq!(read(&mut chain, &shown[..1]).unwrap(), [7.0]);
        restored.sign_next(&key, worker, 7.0).unwrap();
        let after_a_gap = restored.sign_next(&key, worker, 7.0).unwrap();
        let error = read(&mut chain, &[after_a_gap]).unwrap_err();
        assert!(error.ends_with(" is missing"), "{error}");
    }

    #[test]
    fn nobody_can_write_a_receipt_for_someone_else() {
        let mut forged = three_receipts().remove(0);
        forged.text = forged.text.replace("100", "900");
        let error = read(&mut Chain::default(), &[forged]).unwrap_err();
        assert_eq!(error, "number 1 has a wrong signature");

        let of_another = Chain::default().sign_next(&key_of(3), someone(2), 100.0).unwrap();
        let error = read(&mut Chain::default(), &[of_another]).unwrap_err();
        assert_eq!(error, "number 1 is of another node");
    }
}
