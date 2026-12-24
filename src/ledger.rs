//! What this node remembers about the others: which ones its owner trusts, and
//! how reliable their results are.
//!
//! It is a small SQLite database, `ledger.sqlite` in the node's folder.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};

use crate::net::NodeId;

const TABLES: &str = "
    CREATE TABLE IF NOT EXISTS trusted (
        node    TEXT PRIMARY KEY,
        name    TEXT NOT NULL,
        address TEXT              -- only if the owner had to type it
    ) STRICT;
    CREATE TABLE IF NOT EXISTS reliability (
        node      TEXT PRIMARY KEY,
        confirmed INTEGER NOT NULL,  -- right results since the last wrong one
        wrong     INTEGER NOT NULL   -- wrong results, ever
    ) STRICT;
";

pub struct Ledger {
    database: Mutex<Connection>,
}

/// A node that the owner has decided to trust.
#[derive(Debug, Clone, PartialEq)]
pub struct TrustedNode {
    pub id: NodeId,
    pub name: String,
    /// Where to find it, if it cannot be found automatically.
    pub address: Option<SocketAddr>,
}

impl Ledger {
    pub fn open(path: &Path) -> Result<Ledger> {
        let database =
            Connection::open(path).with_context(|| format!("cannot open {}", path.display()))?;
        database.execute_batch(TABLES)?;
        Ok(Ledger { database: Mutex::new(database) })
    }

    pub fn trust(&self, node: &TrustedNode) -> Result<()> {
        let address = node.address.map(|address| address.to_string());
        self.database().execute(
            "INSERT OR REPLACE INTO trusted (node, name, address) VALUES (?, ?, ?)",
            params![node.id.to_string(), node.name, address],
        )?;
        Ok(())
    }

    pub fn distrust(&self, node: NodeId) -> Result<()> {
        self.database().execute("DELETE FROM trusted WHERE node = ?", [node.to_string()])?;
        Ok(())
    }

    pub fn trusted_nodes(&self) -> Result<Vec<TrustedNode>> {
        let database = self.database();
        let mut query =
            database.prepare("SELECT node, name, address FROM trusted ORDER BY name")?;
        let mut rows = query.query([])?;
        let mut nodes = Vec::new();
        while let Some(row) = rows.next()? {
            let address: Option<String> = row.get(2)?;
            nodes.push(TrustedNode {
                id: row.get::<_, String>(0)?.parse()?,
                name: row.get(1)?,
                address: address.map(|address| address.parse()).transpose()?,
            });
        }
        Ok(nodes)
    }

    /// Another machine got the same result as this node.
    pub fn record_confirmed(&self, node: NodeId) -> Result<()> {
        self.database().execute(
            "INSERT INTO reliability (node, confirmed, wrong) VALUES (?, 1, 0)
             ON CONFLICT (node) DO UPDATE SET confirmed = confirmed + 1",
            [node.to_string()],
        )?;
        Ok(())
    }

    /// This node gave a wrong result, so it has to earn our confidence again.
    pub fn record_wrong(&self, node: NodeId) -> Result<()> {
        self.database().execute(
            "INSERT INTO reliability (node, confirmed, wrong) VALUES (?, 0, 1)
             ON CONFLICT (node) DO UPDATE SET confirmed = 0, wrong = wrong + 1",
            [node.to_string()],
        )?;
        Ok(())
    }

    /// How many results of this node were confirmed since the last wrong one,
    /// and how many were wrong.
    pub fn reliability(&self, node: NodeId) -> Result<(u32, u32)> {
        let known = self
            .database()
            .query_row(
                "SELECT confirmed, wrong FROM reliability WHERE node = ?",
                [node.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        Ok(known.unwrap_or((0, 0)))
    }

    fn database(&self) -> MutexGuard<'_, Connection> {
        self.database.lock().unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wrong_result_cancels_the_right_ones() {
        let folder = tempfile::tempdir().unwrap();
        let ledger = Ledger::open(&folder.path().join("ledger.sqlite")).unwrap();
        let node = iroh::SecretKey::generate().public();
        assert_eq!(ledger.reliability(node).unwrap(), (0, 0));
        ledger.record_confirmed(node).unwrap();
        ledger.record_confirmed(node).unwrap();
        assert_eq!(ledger.reliability(node).unwrap(), (2, 0));
        ledger.record_wrong(node).unwrap();
        assert_eq!(ledger.reliability(node).unwrap(), (0, 1));
    }

    #[test]
    fn trust_is_remembered_until_it_is_withdrawn() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("ledger.sqlite");
        let node = TrustedNode {
            id: iroh::SecretKey::generate().public(),
            name: "pc".into(),
            address: Some("192.168.0.2:47600".parse().unwrap()),
        };
        Ledger::open(&path).unwrap().trust(&node).unwrap();

        let ledger = Ledger::open(&path).unwrap();
        assert_eq!(ledger.trusted_nodes().unwrap(), std::slice::from_ref(&node));
        ledger.distrust(node.id).unwrap();
        assert!(ledger.trusted_nodes().unwrap().is_empty());
    }
}
