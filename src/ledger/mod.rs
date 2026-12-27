//! What this node remembers about the others: which ones its owner trusts, how
//! reliable they are, and how much work was done in each direction.
//!
//! It is a small SQLite database, `ledger.sqlite` in the node's folder. Nobody
//! else can write to it, so nobody can give itself credit. What the others say
//! about each other is there too, but apart: see `receipts.rs`.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use anyhow::{Result, ensure};
use iroh::SecretKey;
use rusqlite::{Connection, OptionalExtension, params};
use tokio::sync::watch;

use crate::files;
use crate::net::NodeId;
use crate::net::waking::Waking;

pub mod receipts;

const TABLES: &str = "
    CREATE TABLE IF NOT EXISTS identity (
        node TEXT NOT NULL        -- whose ledger this is
    ) STRICT;
    CREATE TABLE IF NOT EXISTS trusted (
        node    TEXT PRIMARY KEY,
        name    TEXT NOT NULL,
        address TEXT,             -- only if the owner had to type it
        waking  TEXT              -- how to wake it, if it lets us
    ) STRICT;
    CREATE TABLE IF NOT EXISTS history (
        node      TEXT PRIMARY KEY,
        confirmed INTEGER NOT NULL,
        wrong     INTEGER NOT NULL,
        received  REAL NOT NULL,
        given     REAL NOT NULL
    ) STRICT;
";

pub struct Ledger {
    database: Mutex<Connection>,
    /// The identity of this node, which signs its receipts.
    key: SecretKey,
    /// Changes whenever this node signs a receipt.
    news: watch::Sender<()>,
}

/// A node that the owner has decided to trust.
#[derive(Debug, Clone, PartialEq)]
pub struct TrustedNode {
    pub id: NodeId,
    pub name: String,
    /// Where to find it, if it cannot be found automatically.
    pub address: Option<SocketAddr>,
    /// How to wake it when it is asleep, if its owner lets us.
    pub waking: Option<Waking>,
}

/// What we know about a node from working with it.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct History {
    /// How many of its results were confirmed since the last wrong one.
    pub confirmed: u32,
    /// How many of its results were wrong, ever.
    pub wrong: u32,
    /// Credits for the work that it did for us.
    pub received: f64,
    /// Credits for the work that we did for it, as we measured it.
    pub given: f64,
}

impl History {
    /// How much work we still owe this node.
    pub fn debt(&self) -> f64 {
        (self.received - self.given).max(0.0)
    }
}

impl Ledger {
    /// Opens the ledger of the node that has this key. Any 32 bytes are the key of
    /// some node: if ours were damaged, nothing else would tell us.
    pub fn open(path: &Path, key: SecretKey) -> Result<Ledger> {
        let database = files::open_database(path, TABLES)?;
        // The first ledgers did not have this.
        files::add_columns(&database, "trusted", &["waking"])?;
        database.execute_batch(receipts::TABLES)?;
        let us = key.public().to_string();
        let claim = "INSERT INTO identity SELECT ? WHERE NOT EXISTS (SELECT * FROM identity)";
        database.execute(claim, [&us])?;
        let node: String = database.query_row("SELECT node FROM identity", [], |row| row.get(0))?;
        ensure!(node == us, "it is the ledger of another node, so the key has changed");

        let ledger = Ledger { database: Mutex::new(database), key, news: watch::Sender::new(()) };
        // SQLite does not know that some texts are the names of nodes.
        ledger.trusted_nodes()?;
        ledger.debts()?;
        Ok(ledger)
    }

    pub fn trust(&self, node: &TrustedNode) -> Result<()> {
        let address = node.address.map(|address| address.to_string());
        self.database().execute(
            "INSERT OR REPLACE INTO trusted (node, name, address) VALUES (?, ?, ?)",
            params![node.id.to_string(), node.name, address],
        )?;
        Ok(())
    }

    /// Stops trusting a node, and forgets what it has said about others.
    pub fn distrust(&self, node: NodeId) -> Result<()> {
        let mut database = self.database();
        let changes = database.transaction()?;
        changes.execute("DELETE FROM trusted WHERE node = ?", [node.to_string()])?;
        receipts::forget(&changes, node)?;
        Ok(changes.commit()?)
    }

    /// Remembers the name that a trusted node has now. Returns whether it is a
    /// new one.
    pub fn rename(&self, node: NodeId, name: &str) -> Result<bool> {
        let renamed = self.database().execute(
            "UPDATE trusted SET name = ?1 WHERE node = ?2 AND name != ?1",
            params![name, node.to_string()],
        )?;
        Ok(renamed > 0)
    }

    /// Remembers how to wake a trusted node, or that nobody may.
    pub fn remember_waking(&self, node: NodeId, waking: Option<&Waking>) -> Result<()> {
        let waking = waking.map(serde_json::to_string).transpose()?;
        let query = "UPDATE trusted SET waking = ? WHERE node = ?";
        self.database().execute(query, params![waking, node.to_string()])?;
        Ok(())
    }

    pub fn trusted_nodes(&self) -> Result<Vec<TrustedNode>> {
        let database = self.database();
        let mut query =
            database.prepare("SELECT node, name, address, waking FROM trusted ORDER BY name")?;
        let mut rows = query.query([])?;
        let mut nodes = Vec::new();
        while let Some(row) = rows.next()? {
            let (address, waking): (Option<String>, Option<String>) = (row.get(2)?, row.get(3)?);
            nodes.push(TrustedNode {
                id: row.get::<_, String>(0)?.parse()?,
                name: row.get(1)?,
                address: address.map(|address| address.parse()).transpose()?,
                // If this makes no sense, the node will tell us again.
                waking: waking.and_then(|waking| serde_json::from_str(&waking).ok()),
            });
        }
        Ok(nodes)
    }

    pub fn history(&self, node: NodeId) -> Result<History> {
        history(&self.database(), node)
    }

    /// Another machine got the same result as this node.
    pub fn record_confirmed(&self, node: NodeId) -> Result<()> {
        add(&self.database(), node, History { confirmed: 1, ..Default::default() })
    }

    /// We did some work for this node.
    pub fn record_given(&self, node: NodeId, credits: f64) -> Result<()> {
        add(&self.database(), node, History { given: credits, ..Default::default() })
    }

    /// This node did some work for us. We sign a receipt for it.
    pub fn record_received(&self, node: NodeId, credits: f64) -> Result<()> {
        let mut database = self.database();
        let changes = database.transaction()?;
        add(&changes, node, History { received: credits, ..Default::default() })?;
        receipts::sign_next(&changes, &self.key, node, credits)?;
        changes.commit()?;
        self.news.send_replace(());
        Ok(())
    }

    /// This node gave a wrong result. It has to earn our confidence again, and
    /// we no longer owe it anything: otherwise lying would pay, because most
    /// lies are not found. We sign for this too, so our friends will know.
    pub fn record_wrong(&self, node: NodeId) -> Result<()> {
        let mut database = self.database();
        let changes = database.transaction()?;
        let debt = history(&changes, node)?.debt();
        add(&changes, node, History { wrong: 1, ..Default::default() })?;
        changes.execute(
            "UPDATE history SET confirmed = 0, received = MIN(received, given) WHERE node = ?",
            [node.to_string()],
        )?;
        if debt > 0.0 {
            receipts::sign_next(&changes, &self.key, node, -debt)?;
        }
        changes.commit()?;
        self.news.send_replace(());
        Ok(())
    }

    fn database(&self) -> MutexGuard<'_, Connection> {
        self.database.lock().unwrap()
    }
}

fn history(database: &Connection, node: NodeId) -> Result<History> {
    let known = database
        .query_row(
            "SELECT confirmed, wrong, received, given FROM history WHERE node = ?",
            [node.to_string()],
            |row| {
                Ok(History {
                    confirmed: row.get(0)?,
                    wrong: row.get(1)?,
                    received: row.get(2)?,
                    given: row.get(3)?,
                })
            },
        )
        .optional()?;
    Ok(known.unwrap_or_default())
}

fn add(database: &Connection, node: NodeId, more: History) -> Result<()> {
    database.execute(
        "INSERT INTO history (node, confirmed, wrong, received, given)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (node) DO UPDATE SET
             confirmed = confirmed + ?2,
             wrong = wrong + ?3,
             received = received + ?4,
             given = given + ?5",
        params![node.to_string(), more.confirmed, more.wrong, more.received, more.given],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::round::tests::{key_of, someone};

    fn empty_ledger() -> Ledger {
        Ledger::open(Path::new(":memory:"), key_of(0)).unwrap()
    }

    #[test]
    fn what_we_owe_is_what_we_received_minus_what_we_gave() {
        let (ledger, node) = (empty_ledger(), someone(1));
        assert_eq!(ledger.history(node).unwrap(), History::default());
        ledger.record_received(node, 100.0).unwrap();
        ledger.record_received(node, 50.0).unwrap();
        ledger.record_given(node, 30.0).unwrap();
        assert_eq!(ledger.history(node).unwrap().debt(), 120.0);

        ledger.record_given(node, 500.0).unwrap();
        assert_eq!(ledger.history(node).unwrap().debt(), 0.0);
        assert_eq!(ledger.history(someone(2)).unwrap().debt(), 0.0);
    }

    #[test]
    fn a_wrong_result_costs_all_credit_and_all_confidence() {
        let (ledger, node) = (empty_ledger(), someone(1));
        ledger.record_confirmed(node).unwrap();
        ledger.record_received(node, 100.0).unwrap();
        ledger.record_given(node, 30.0).unwrap();
        ledger.record_wrong(node).unwrap();
        let history = ledger.history(node).unwrap();
        assert_eq!((history.confirmed, history.wrong, history.debt()), (0, 1, 0.0));

        ledger.record_received(node, 10.0).unwrap();
        assert_eq!(ledger.history(node).unwrap().debt(), 10.0, "it can start again");
    }

    #[test]
    fn another_node_cannot_use_our_ledger() {
        let folder = tempfile::tempdir().unwrap();
        let open = |node| Ledger::open(&folder.path().join("ledger.sqlite"), key_of(node));
        assert!(open(0).is_ok());
        let error = open(1).err().unwrap().to_string();
        assert!(error.contains("the ledger of another node"), "{error}");
        assert!(open(0).is_ok());
    }

    /// SQLite finds nothing wrong there. But the node would, in the middle of a job.
    #[test]
    fn a_ledger_with_a_damaged_name_does_not_open() {
        let folder = tempfile::tempdir().unwrap();
        for table in ["trusted", "history"] {
            let open = || Ledger::open(&folder.path().join(table), key_of(0));
            let ledger = open().unwrap();
            let node =
                TrustedNode { id: someone(1), name: "pc".into(), address: None, waking: None };
            ledger.trust(&node).unwrap();
            ledger.record_received(node.id, 1.0).unwrap();
            let damage = format!("UPDATE {table} SET node = '?' || substr(node, 2)");
            assert_eq!(ledger.database().execute(&damage, []).unwrap(), 1);
            drop(ledger);
            assert!(open().is_err(), "{table}");
        }
    }

    #[test]
    fn trust_is_remembered_until_it_is_withdrawn() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("ledger.sqlite");
        let node = TrustedNode {
            id: someone(1),
            name: "pc".into(),
            address: Some("192.168.0.2:47600".parse().unwrap()),
            waking: None,
        };
        Ledger::open(&path, key_of(0)).unwrap().trust(&node).unwrap();

        let ledger = Ledger::open(&path, key_of(0)).unwrap();
        assert_eq!(ledger.trusted_nodes().unwrap(), std::slice::from_ref(&node));
        ledger.distrust(node.id).unwrap();
        assert!(ledger.trusted_nodes().unwrap().is_empty());
    }

    #[test]
    fn how_to_wake_a_machine_is_remembered_while_it_sleeps() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("ledger.sqlite");
        let open = || Ledger::open(&path, key_of(0)).unwrap();
        let node = TrustedNode { id: someone(1), name: "pc".into(), address: None, waking: None };
        open().trust(&node).unwrap();
        // This is what an earlier version leaves.
        open().database().execute_batch("ALTER TABLE trusted DROP COLUMN waking").unwrap();
        assert_eq!(open().trusted_nodes().unwrap(), std::slice::from_ref(&node));

        let cards = vec!["3c:7c:3f:10:ab:01".parse().unwrap()];
        let waking = Waking { cards, hours: "22-8".parse().unwrap() };
        for waking in [Some(waking), None] {
            open().remember_waking(node.id, waking.as_ref()).unwrap();
            assert_eq!(open().trusted_nodes().unwrap()[0].waking, waking);
        }
        open().database().execute("UPDATE trusted SET waking = 'nonsense'", []).unwrap();
        assert_eq!(open().trusted_nodes().unwrap(), [node], "it is still a friend");
    }

    #[test]
    fn only_a_node_that_is_trusted_can_change_its_name() {
        let ledger = empty_ledger();
        let [pc, mac] = [(1, "pc"), (2, "mac")].map(|(number, name)| TrustedNode {
            id: someone(number),
            name: name.into(),
            address: None,
            waking: None,
        });
        ledger.trust(&pc).unwrap();
        ledger.trust(&mac).unwrap();
        assert!(ledger.rename(pc.id, "office pc").unwrap());
        assert!(!ledger.rename(pc.id, "office pc").unwrap(), "this is not news");
        assert!(!ledger.rename(someone(3), "stranger").unwrap());
        let names = ledger.trusted_nodes().unwrap().into_iter().map(|node| node.name);
        assert_eq!(names.collect::<Vec<_>>(), ["mac", "office pc"]);
    }
}
