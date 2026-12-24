//! What this node remembers about the others: which ones its owner trusts.
//!
//! It is a small SQLite database, `ledger.sqlite` in the node's folder.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use anyhow::{Context, Result};
use rusqlite::{Connection, params};

use crate::net::NodeId;

const TABLES: &str = "
    CREATE TABLE IF NOT EXISTS trusted (
        node    TEXT PRIMARY KEY,
        name    TEXT NOT NULL,
        address TEXT              -- only if the owner had to type it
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

    fn database(&self) -> MutexGuard<'_, Connection> {
        self.database.lock().unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
