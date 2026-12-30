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
use crate::net::speed::Line;
use crate::net::waking::Waking;

pub mod receipts;

const TABLES: &str = "
    CREATE TABLE IF NOT EXISTS identity (
        node TEXT NOT NULL        -- whose ledger this is
    ) STRICT;
    CREATE TABLE IF NOT EXISTS trusted (
        node     TEXT PRIMARY KEY,
        name     TEXT NOT NULL,   -- what it calls itself
        address  TEXT,            -- only if the owner had to type it
        waking   TEXT,            -- how to wake it, if it lets us
        nickname TEXT,            -- what our owner calls it instead
        line     TEXT             -- how fast files travel to it and from it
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
    /// What it calls itself.
    pub own_name: String,
    /// What our owner calls it instead, which nobody else needs to know.
    pub nickname: Option<String>,
    /// Where to find it, if it cannot be found automatically.
    pub address: Option<SocketAddr>,
    /// How to wake it when it is asleep, if its owner lets us.
    pub waking: Option<Waking>,
    /// How fast files travel to it and from it, as we measured it last.
    pub line: Line,
}

impl TrustedNode {
    /// How to call it when speaking to our owner.
    pub fn name(&self) -> &str {
        self.nickname.as_ref().unwrap_or(&self.own_name)
    }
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
        // The first ledgers did not have these.
        files::add_columns(&database, "trusted", "TEXT", &["waking", "nickname", "line"])?;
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

    /// Trusts a node from now on. If we do already, what else we know about it
    /// stays.
    pub fn trust(&self, node: NodeId, name: &str, address: Option<SocketAddr>) -> Result<()> {
        let address = address.map(|address| address.to_string());
        self.database().execute(
            "INSERT INTO trusted (node, name, address) VALUES (?1, ?2, ?3)
             ON CONFLICT (node) DO UPDATE SET name = ?2, address = ?3",
            params![node.to_string(), name, address],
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

    /// Remembers what a trusted node calls itself now. Returns whether this is
    /// news.
    pub fn rename(&self, node: NodeId, name: &str) -> Result<bool> {
        let renamed = self.database().execute(
            "UPDATE trusted SET name = ?1 WHERE node = ?2 AND name != ?1",
            params![name, node.to_string()],
        )?;
        Ok(renamed > 0)
    }

    /// Changes what our owner calls a trusted node. Without a nickname, it is what
    /// the node calls itself.
    pub fn give_nickname(&self, node: NodeId, nickname: Option<&str>) -> Result<()> {
        let query = "UPDATE trusted SET nickname = ? WHERE node = ?";
        self.database().execute(query, params![nickname, node.to_string()])?;
        Ok(())
    }

    /// Remembers how to wake a trusted node, or that nobody may.
    pub fn remember_waking(&self, node: NodeId, waking: Option<&Waking>) -> Result<()> {
        let waking = waking.map(serde_json::to_string).transpose()?;
        let query = "UPDATE trusted SET waking = ? WHERE node = ?";
        self.database().execute(query, params![waking, node.to_string()])?;
        Ok(())
    }

    /// Remembers how fast files travel to a trusted node and from it.
    pub fn remember_line(&self, node: NodeId, line: Line) -> Result<()> {
        let query = "UPDATE trusted SET line = ?1 WHERE node = ?2 AND line IS NOT ?1";
        let line = serde_json::to_string(&line)?;
        self.database().execute(query, params![line, node.to_string()])?;
        Ok(())
    }

    pub fn trusted_nodes(&self) -> Result<Vec<TrustedNode>> {
        let database = self.database();
        let mut query =
            database.prepare("SELECT node, name, nickname, address, waking, line FROM trusted")?;
        let mut rows = query.query([])?;
        let mut nodes = Vec::new();
        while let Some(row) = rows.next()? {
            let text = |column| row.get::<_, Option<String>>(column);
            nodes.push(TrustedNode {
                id: row.get::<_, String>(0)?.parse()?,
                own_name: row.get(1)?,
                nickname: row.get(2)?,
                address: text(3)?.map(|address| address.parse()).transpose()?,
                // If these make no sense, we will soon know again.
                waking: text(4)?.and_then(|waking| serde_json::from_str(&waking).ok()),
                line: text(5)?
                    .and_then(|line| serde_json::from_str(&line).ok())
                    .unwrap_or_default(),
            });
        }
        nodes.sort_by(|one, other| one.name().cmp(other.name()));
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
            ledger.trust(someone(1), "pc", None).unwrap();
            ledger.record_received(someone(1), 1.0).unwrap();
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
        let address = Some("192.168.0.2:47600".parse().unwrap());
        Ledger::open(&path, key_of(0)).unwrap().trust(someone(1), "pc", address).unwrap();

        let ledger = Ledger::open(&path, key_of(0)).unwrap();
        assert_eq!(ledger.trusted_nodes().unwrap(), [TrustedNode { address, ..pc() }]);
        ledger.distrust(someone(1)).unwrap();
        assert!(ledger.trusted_nodes().unwrap().is_empty());
    }

    fn pc() -> TrustedNode {
        let own_name = "pc".into();
        let line = Line::default();
        TrustedNode { id: someone(1), own_name, nickname: None, address: None, waking: None, line }
    }

    #[test]
    fn how_to_wake_a_machine_is_remembered_while_it_sleeps() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("ledger.sqlite");
        let open = || Ledger::open(&path, key_of(0)).unwrap();
        open().trust(pc().id, "pc", None).unwrap();
        // This is what an earlier version leaves.
        for column in ["waking", "nickname", "line"] {
            let forget = format!("ALTER TABLE trusted DROP COLUMN {column}");
            open().database().execute_batch(&forget).unwrap();
        }
        assert_eq!(open().trusted_nodes().unwrap(), [pc()]);

        let cards = vec!["3c:7c:3f:10:ab:01".parse().unwrap()];
        let waking = Waking { cards, hours: "22-8".parse().unwrap() };
        for waking in [Some(waking), None] {
            open().remember_waking(pc().id, waking.as_ref()).unwrap();
            assert_eq!(open().trusted_nodes().unwrap()[0].waking, waking);
        }
        open().database().execute("UPDATE trusted SET waking = 'nonsense'", []).unwrap();
        assert_eq!(open().trusted_nodes().unwrap(), [pc()], "it is still a friend");
    }

    #[test]
    fn a_line_is_remembered_as_it_was_measured_last() {
        let ledger = empty_ledger();
        ledger.trust(pc().id, "pc", None).unwrap();
        for speed in [90, 11] {
            let line = Line { sending: Some(speed), receiving: None };
            ledger.remember_line(pc().id, line).unwrap();
            assert_eq!(ledger.trusted_nodes().unwrap(), [TrustedNode { line, ..pc() }]);
        }
        ledger.database().execute("UPDATE trusted SET line = 'nonsense'", []).unwrap();
        assert_eq!(ledger.trusted_nodes().unwrap(), [pc()], "it is still a friend");
    }

    #[test]
    fn only_a_node_that_is_trusted_can_change_its_name() {
        let ledger = empty_ledger();
        let (pc, mac) = (someone(1), someone(2));
        ledger.trust(pc, "pc", None).unwrap();
        ledger.trust(mac, "mac", None).unwrap();
        assert!(ledger.rename(pc, "office pc").unwrap());
        assert!(!ledger.rename(pc, "office pc").unwrap(), "this is not news");
        assert!(!ledger.rename(someone(3), "stranger").unwrap());
        assert_eq!(names(&ledger), ["mac", "office pc"]);
    }

    fn names(ledger: &Ledger) -> Vec<String> {
        let nodes = ledger.trusted_nodes().unwrap();
        nodes.iter().map(|node| node.name().to_owned()).collect()
    }

    #[test]
    fn a_nickname_stays_whatever_a_node_calls_itself() {
        let (ledger, pc) = (empty_ledger(), someone(1));
        ledger.trust(pc, "pc", None).unwrap();
        ledger.trust(someone(2), "mac", None).unwrap();
        ledger.give_nickname(pc, Some("attic")).unwrap();
        assert_eq!(names(&ledger), ["attic", "mac"], "they are in the order that is seen");

        ledger.rename(pc, "office pc").unwrap();
        ledger.trust(pc, "office pc", None).unwrap();
        assert_eq!(names(&ledger), ["attic", "mac"]);
        ledger.give_nickname(pc, None).unwrap();
        assert_eq!(names(&ledger), ["mac", "office pc"]);
    }
}
