//! The receipts in the ledger: our own, which we show to our friends, and what
//! we have read in theirs.
//!
//! Of the receipts of a friend we only remember how much each worker did for
//! it, and where we stopped reading. `receipt.rs` explains why this is enough to
//! notice if some are missing later.

use anyhow::{Result, ensure};
use iroh::{SecretKey, Signature};
use rusqlite::{Connection, OptionalExtension, params};
use tokio::sync::watch;

use super::Ledger;
use crate::debts::Debts;
use crate::net::NodeId;
use crate::receipt::{Chain, SignedReceipt};

/// As many as can be sent and checked in a moment.
pub const MOST_AT_ONCE: usize = 100;
/// Far more than there are on a local network. A node could invent workers
/// without end, and fill our disk with them.
const MOST_WORKERS: u32 = 1000;

pub(super) const TABLES: &str = "
    CREATE TABLE IF NOT EXISTS signed (  -- our own receipts
        number    INTEGER PRIMARY KEY,
        hash      TEXT NOT NULL,
        text      TEXT NOT NULL,         -- exactly what was signed
        signature BLOB NOT NULL
    ) STRICT;
    CREATE TABLE IF NOT EXISTS read (    -- how far we have read those of others
        requester TEXT PRIMARY KEY,
        length    INTEGER NOT NULL,      -- the number of the last one
        hash      TEXT NOT NULL,
        doubt     TEXT                   -- why we do not believe them, if so
    ) STRICT;
    CREATE TABLE IF NOT EXISTS work (    -- what they say, added up
        requester TEXT NOT NULL,
        worker    TEXT NOT NULL,
        credits   REAL NOT NULL,
        PRIMARY KEY (requester, worker)
    ) STRICT;
";

/// What the nodes that we trust owe each other, without what was given back
/// already. Those that we do not believe are left out.
const DEBTS_OF_FRIENDS: &str = "
    WITH friends AS (
        SELECT node FROM trusted JOIN read ON requester = node WHERE doubt IS NULL
    )
    SELECT debt.requester, debt.worker, debt.credits - IFNULL(back.credits, 0)
    FROM work AS debt LEFT JOIN work AS back
        ON (back.requester, back.worker) = (debt.worker, debt.requester)
    WHERE debt.credits > IFNULL(back.credits, 0)
        AND debt.requester IN friends AND debt.worker IN friends
";

impl Ledger {
    /// Reports when we sign more receipts.
    pub fn news(&self) -> watch::Receiver<()> {
        self.news.subscribe()
    }

    /// Our receipts after this number, in order, and at most `MOST_AT_ONCE`.
    /// Each comes with its own number.
    pub fn our_receipts(&self, after: u32) -> Result<Vec<(u32, SignedReceipt)>> {
        let database = self.database();
        let mut query = database.prepare(
            "SELECT number, text, signature FROM signed WHERE number > ? ORDER BY number LIMIT ?",
        )?;
        let receipts = query.query_map(params![after, MOST_AT_ONCE as u32], |row| {
            let signature = Signature::from_bytes(&row.get(2)?);
            Ok((row.get(0)?, SignedReceipt { text: row.get(1)?, signature }))
        })?;
        Ok(receipts.collect::<rusqlite::Result<_>>()?)
    }

    /// Goes on after some of our receipts were lost, which others may have read.
    pub fn sign_totals(&self) -> Result<()> {
        let mut database = self.database();
        let changes = database.transaction()?;
        let mut chain = our_chain(&changes)?;
        let all = "SELECT node, received FROM history WHERE received > 0";
        let mut owed: Vec<(String, f64)> = changes
            .prepare(all)?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        // Even if nobody has worked for us, there must be something to show.
        owed.push((self.key.public().to_string(), 0.0));
        for (worker, credits) in owed {
            let receipt = chain.sign_total(&self.key, worker.parse()?, credits)?;
            keep(&changes, &chain, &receipt)?;
        }
        Ok(changes.commit()?)
    }

    /// The number of the last receipt of another node that we have read.
    pub fn receipts_read_from(&self, requester: NodeId) -> Result<u32> {
        Ok(chain_of(&self.database(), requester)?.length)
    }

    /// Adds up the next receipts of another node, without those that we know
    /// already. If they do not fit, nothing changes.
    pub fn read_receipts(&self, requester: NodeId, receipts: &[SignedReceipt]) -> Result<()> {
        // While we check them, nobody else can use the ledger.
        ensure!(receipts.len() <= MOST_AT_ONCE, "there are too many at once");
        let mut database = self.database();
        let changes = database.transaction()?;
        let mut chain = chain_of(&changes, requester)?;
        for signed in receipts {
            if let Some(receipt) = chain.read_next(requester, signed)? {
                // Nobody can lose more than it had, or it would seem to owe. And
                // a total takes nothing back, even if it is less than we knew.
                changes.execute(
                    "INSERT INTO work VALUES (?1, ?2, MAX(0.0, ?3))
                     ON CONFLICT DO UPDATE SET credits =
                         CASE WHEN ?4 THEN MAX(credits, ?3) ELSE MAX(0.0, credits + ?3) END",
                    params![
                        requester.to_string(),
                        receipt.worker.to_string(),
                        receipt.credits,
                        receipt.is_total
                    ],
                )?;
            }
        }
        let workers: u32 = changes.query_row(
            "SELECT COUNT(*) FROM work WHERE requester = ?",
            [requester.to_string()],
            |row| row.get(0),
        )?;
        ensure!(workers <= MOST_WORKERS, "they name too many workers");
        changes.execute(
            "INSERT OR REPLACE INTO read (requester, length, hash) VALUES (?, ?, ?)",
            params![requester.to_string(), chain.length, chain.hash],
        )?;
        Ok(changes.commit()?)
    }

    /// Remembers why we do not believe the receipts of another node, until they
    /// make sense again.
    pub fn doubt(&self, requester: NodeId, why: &str) -> Result<()> {
        self.database().execute(
            "INSERT INTO read (requester, length, hash, doubt) VALUES (?1, 0, '', ?2)
             ON CONFLICT DO UPDATE SET doubt = ?2",
            params![requester.to_string(), why],
        )?;
        Ok(())
    }

    /// Why we do not believe the receipts of another node, if so.
    pub fn doubt_about(&self, requester: NodeId) -> Result<Option<String>> {
        let doubt = self
            .database()
            .query_row(
                "SELECT doubt FROM read WHERE requester = ?",
                [requester.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(doubt.flatten())
    }

    /// How much of our work this requester has signed for.
    pub fn signed_for_by(&self, requester: NodeId) -> Result<f64> {
        let us = self.key.public();
        let credits = self.database().query_row(
            "SELECT TOTAL(credits) FROM work WHERE requester = ? AND worker = ?",
            [requester.to_string(), us.to_string()],
            |row| row.get(0),
        )?;
        Ok(credits)
    }

    /// Who owes work to whom, as far as we know.
    pub fn debts(&self) -> Result<Debts> {
        let database = self.database();
        let mut debts = Debts::default();
        let mut query = database.prepare_cached("SELECT node, received - given FROM history")?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            debts.ours.insert(row.get::<_, String>(0)?.parse()?, row.get(1)?);
        }
        let mut query = database.prepare_cached(DEBTS_OF_FRIENDS)?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let friend = row.get::<_, String>(0)?.parse()?;
            let debts = debts.of_friends.entry(friend).or_default();
            debts.insert(row.get::<_, String>(1)?.parse()?, row.get(2)?);
        }
        Ok(debts)
    }
}

/// Signs our next receipt.
pub(super) fn sign_next(
    database: &Connection,
    key: &SecretKey,
    worker: NodeId,
    credits: f64,
) -> Result<()> {
    let mut chain = our_chain(database)?;
    let receipt = chain.sign_next(key, worker, credits)?;
    keep(database, &chain, &receipt)
}

/// Keeps a receipt that we have just signed, the last of this chain.
fn keep(database: &Connection, chain: &Chain, receipt: &SignedReceipt) -> Result<()> {
    database.execute(
        "INSERT INTO signed (number, hash, text, signature) VALUES (?, ?, ?, ?)",
        params![chain.length, chain.hash, receipt.text, receipt.signature.to_bytes()],
    )?;
    Ok(())
}

/// Forgets what we have read in the receipts of another node.
pub(super) fn forget(database: &Connection, requester: NodeId) -> Result<()> {
    database.execute("DELETE FROM read WHERE requester = ?", [requester.to_string()])?;
    database.execute("DELETE FROM work WHERE requester = ?", [requester.to_string()])?;
    Ok(())
}

/// How far our own receipts go.
fn our_chain(database: &Connection) -> Result<Chain> {
    read_chain(database, "SELECT number, hash FROM signed ORDER BY number DESC LIMIT 1", [])
}

/// How far we have read the receipts of another node.
fn chain_of(database: &Connection, requester: NodeId) -> Result<Chain> {
    let known = "SELECT length, hash FROM read WHERE requester = ?";
    read_chain(database, known, [requester.to_string()])
}

fn read_chain(database: &Connection, query: &str, of: impl rusqlite::Params) -> Result<Chain> {
    let chain =
        database.query_row(query, of, |row| Ok(Chain { length: row.get(0)?, hash: row.get(1)? }));
    Ok(chain.optional()?.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::ledger::{History, TrustedNode};
    use crate::round::tests::{key_of, someone};

    const US: u8 = 0;
    const LAPTOP: u8 = 1;
    const PC: u8 = 2;
    const TABLET: u8 = 3;

    /// They all trust each other.
    fn ledger_of(node: u8) -> Ledger {
        let ledger = Ledger::open(Path::new(":memory:"), key_of(node)).unwrap();
        [US, LAPTOP, PC, TABLET].into_iter().for_each(|other| trust(&ledger, other));
        ledger
    }

    fn trust(ledger: &Ledger, node: u8) {
        let (id, name) = (someone(node), "friend".into());
        let node = TrustedNode { id, name, address: None, waking: None };
        ledger.trust(&node).unwrap();
    }

    /// Lets one node read all the receipts of another, from the last one that it
    /// knows.
    fn read_all(reader: &Ledger, shown: &Ledger) -> Result<()> {
        let requester = shown.key.public();
        let mut after = reader.receipts_read_from(requester)?.saturating_sub(1);
        loop {
            let (numbers, receipts): (Vec<u32>, Vec<_>) =
                shown.our_receipts(after)?.into_iter().unzip();
            reader.read_receipts(requester, &receipts)?;
            if receipts.len() < MOST_AT_ONCE {
                return Ok(());
            }
            after = *numbers.last().unwrap();
        }
    }

    /// What the laptop owes the pc, as far as this node knows.
    fn debt_of_the_laptop(ledger: &Ledger) -> f64 {
        ledger.debts().unwrap().of_friends_to(someone(PC))
    }

    #[test]
    fn whoever_reads_all_receipts_knows_who_owes_what() {
        let [us, laptop, pc] = [US, LAPTOP, PC].map(ledger_of);
        for _ in 0..250 {
            laptop.record_received(someone(PC), 2.0).unwrap();
        }
        pc.record_received(someone(LAPTOP), 100.0).unwrap();
        read_all(&us, &laptop).unwrap();
        assert_eq!(debt_of_the_laptop(&us), 0.0, "the pc has not shown its receipts yet");
        read_all(&us, &pc).unwrap();
        assert_eq!(debt_of_the_laptop(&us), 400.0);

        laptop.record_received(someone(PC), 50.0).unwrap();
        read_all(&us, &laptop).unwrap();
        read_all(&us, &laptop).unwrap();
        assert_eq!(debt_of_the_laptop(&us), 450.0, "nothing counts twice");
    }

    #[test]
    fn a_worker_sees_what_the_requester_has_signed_for() {
        let [laptop, pc] = [LAPTOP, PC].map(ledger_of);
        laptop.record_received(someone(PC), 30.0).unwrap();
        laptop.record_received(someone(TABLET), 500.0).unwrap();
        read_all(&pc, &laptop).unwrap();
        assert_eq!(pc.signed_for_by(someone(LAPTOP)).unwrap(), 30.0);
    }

    #[test]
    fn a_liar_loses_its_credit_with_our_friends_too() {
        let [us, laptop, pc] = [US, LAPTOP, PC].map(ledger_of);
        laptop.record_received(someone(PC), 100.0).unwrap();
        laptop.record_wrong(someone(PC)).unwrap();
        read_all(&us, &pc).unwrap();
        read_all(&us, &laptop).unwrap();
        assert_eq!(debt_of_the_laptop(&us), 0.0);

        laptop.record_received(someone(PC), 10.0).unwrap();
        read_all(&us, &laptop).unwrap();
        assert_eq!(debt_of_the_laptop(&us), 10.0, "it can start again");
    }

    /// What the laptop owes the tablet too, as far as this node knows.
    fn debts_of_the_laptop(ledger: &Ledger) -> [f64; 2] {
        [PC, TABLET].map(|worker| ledger.debts().unwrap().of_friends_to(someone(worker)))
    }

    /// Our friend has read more than the laptop itself remembers.
    #[test]
    fn whoever_has_lost_some_receipts_cannot_take_anything_back() {
        let [us, laptop, restored, pc, tablet] = [US, LAPTOP, LAPTOP, PC, TABLET].map(ledger_of);
        for ledger in [&pc, &tablet] {
            read_all(&us, ledger).unwrap();
        }
        for ledger in [&laptop, &restored] {
            ledger.record_received(someone(PC), 100.0).unwrap();
        }
        read_all(&us, &laptop).unwrap();
        // The tablet has worked for the laptop too, but we did not know yet.
        restored.record_received(someone(TABLET), 20.0).unwrap();
        for _ in 0..4 {
            laptop.record_received(someone(PC), 100.0).unwrap();
        }
        read_all(&us, &laptop).unwrap();
        assert_eq!(debts_of_the_laptop(&us), [500.0, 0.0]);

        restored.sign_totals().unwrap();
        read_all(&us, &restored).unwrap();
        assert_eq!(debts_of_the_laptop(&us), [500.0, 20.0]);
        restored.record_received(someone(PC), 7.0).unwrap();
        read_all(&us, &restored).unwrap();
        assert_eq!(debts_of_the_laptop(&us), [507.0, 20.0]);

        let newcomer = ledger_of(US);
        for ledger in [&pc, &tablet, &restored] {
            read_all(&newcomer, ledger).unwrap();
        }
        assert_eq!(debts_of_the_laptop(&newcomer), [107.0, 20.0], "it has seen no more than this");
    }

    #[test]
    fn whoever_has_lost_all_its_receipts_still_has_something_to_show() {
        let restored = ledger_of(LAPTOP);
        restored.sign_totals().unwrap();
        let shown = restored.our_receipts(0).unwrap();
        assert!(!shown.is_empty());
        let us = ledger_of(US);
        read_all(&us, &restored).unwrap();
        assert_eq!(debts_of_the_laptop(&us), [0.0, 0.0]);
    }

    #[test]
    fn nobody_can_make_debts_for_others() {
        let [us, laptop] = [US, LAPTOP].map(ledger_of);
        laptop.record_received(someone(PC), 10.0).unwrap();
        read_all(&us, &laptop).unwrap();
        // The pc takes back a debt that it never had.
        let receipt = Chain::default().sign_next(&key_of(PC), someone(LAPTOP), -500.0).unwrap();
        us.read_receipts(someone(PC), &[receipt]).unwrap();
        assert_eq!(debt_of_the_laptop(&us), 10.0);
    }

    #[test]
    fn receipts_that_do_not_fit_change_nothing() {
        let [us, laptop, another, pc] = [US, LAPTOP, LAPTOP, PC].map(ledger_of);
        read_all(&us, &pc).unwrap();
        laptop.record_received(someone(PC), 100.0).unwrap();
        read_all(&us, &laptop).unwrap();
        for _ in 0..3 {
            another.record_received(someone(PC), 1.0).unwrap();
        }
        let error = read_all(&us, &another).unwrap_err();
        assert_eq!(error.to_string(), "number 1 has changed");
        assert_eq!(us.receipts_read_from(someone(LAPTOP)).unwrap(), 1);
        assert_eq!(debt_of_the_laptop(&us), 100.0);
    }

    #[test]
    fn whoever_is_doubted_does_not_count_until_its_receipts_make_sense_again() {
        let [us, laptop, pc] = [US, LAPTOP, PC].map(ledger_of);
        laptop.record_received(someone(PC), 100.0).unwrap();
        read_all(&us, &laptop).unwrap();
        read_all(&us, &pc).unwrap();
        for node in [LAPTOP, PC] {
            us.doubt(someone(node), "number 2 has changed").unwrap();
            let doubt = us.doubt_about(someone(node)).unwrap();
            assert_eq!(doubt.unwrap(), "number 2 has changed");
            assert_eq!(debt_of_the_laptop(&us), 0.0);

            read_all(&us, if node == PC { &pc } else { &laptop }).unwrap();
            assert_eq!(us.doubt_about(someone(node)).unwrap(), None);
            assert_eq!(debt_of_the_laptop(&us), 100.0);
        }
    }

    #[test]
    fn what_a_node_said_is_forgotten_when_we_stop_trusting_it() {
        let [us, laptop, older, pc] = [US, LAPTOP, LAPTOP, PC].map(ledger_of);
        laptop.record_received(someone(PC), 100.0).unwrap();
        read_all(&us, &laptop).unwrap();
        read_all(&us, &pc).unwrap();
        us.distrust(someone(LAPTOP)).unwrap();
        assert_eq!(debt_of_the_laptop(&us), 0.0);
        assert_eq!(us.receipts_read_from(someone(LAPTOP)).unwrap(), 0);

        // If we trust it again, it can start from the beginning.
        trust(&us, LAPTOP);
        older.record_received(someone(PC), 30.0).unwrap();
        read_all(&us, &older).unwrap();
        assert_eq!(debt_of_the_laptop(&us), 30.0);
    }

    /// Some of its receipts may arrive before the connection is closed.
    #[test]
    fn whoever_is_no_longer_trusted_does_not_count_whatever_it_still_says() {
        let [us, laptop, pc] = [US, LAPTOP, PC].map(ledger_of);
        laptop.record_received(someone(PC), 100.0).unwrap();
        read_all(&us, &pc).unwrap();
        us.distrust(someone(LAPTOP)).unwrap();
        read_all(&us, &laptop).unwrap();
        assert_eq!(debt_of_the_laptop(&us), 0.0);
    }

    #[test]
    fn nobody_can_overwhelm_us_with_invented_workers() {
        let us = ledger_of(US);
        let (mut chain, key) = (Chain::default(), key_of(LAPTOP));
        let mut invent = |workers: usize| {
            let receipts: Vec<_> = (0..workers)
                .map(|_| chain.sign_next(&key, SecretKey::generate().public(), 1.0).unwrap())
                .collect();
            us.read_receipts(someone(LAPTOP), &receipts).map_err(|error| error.to_string())
        };
        for _ in 0..MOST_WORKERS as usize / MOST_AT_ONCE {
            invent(MOST_AT_ONCE).unwrap();
        }
        assert_eq!(invent(1).unwrap_err(), "they name too many workers");
        assert_eq!(invent(MOST_AT_ONCE + 1).unwrap_err(), "there are too many at once");
    }

    #[test]
    fn what_others_say_does_not_change_our_own_accounts() {
        let [us, laptop] = [US, LAPTOP].map(ledger_of);
        laptop.record_received(someone(US), 100.0).unwrap();
        laptop.record_received(someone(PC), 100.0).unwrap();
        read_all(&us, &laptop).unwrap();
        for node in [LAPTOP, PC] {
            assert_eq!(us.history(someone(node)).unwrap(), History::default());
        }
    }
}
