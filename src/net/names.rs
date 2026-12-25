//! What the nodes call each other.
//!
//! Each node says its own name to those that it is connected with. The
//! connection proves who is speaking, so nobody can rename someone else. What
//! discovery hears proves nothing, so it only names strangers.

use anyhow::{Result, ensure};
use iroh::endpoint::Connection;
use tracing::{info, warn};

use super::{NodeId, fingerprint};
use crate::node::Node;
use crate::runner::printable;

const LONGEST_NAME: usize = 40;
/// A letter takes four bytes at most.
const MOST_BYTES: usize = 4 * LONGEST_NAME;

/// Tells the other node our name, and again whenever our owner changes it,
/// until the connection ends.
pub async fn tell_ours(node: &Node, connection: &Connection) {
    let mut our_name = node.name.subscribe();
    loop {
        let name = our_name.borrow_and_update().clone();
        if tell(&name, connection).await.is_err() {
            return; // The connection has ended.
        }
        tokio::select! {
            Ok(()) = our_name.changed() => {}
            _ = connection.closed() => return,
        }
    }
}

async fn tell(name: &str, connection: &Connection) -> Result<()> {
    let mut stream = connection.open_uni().await?;
    stream.write_all(name.as_bytes()).await?;
    Ok(stream.finish()?)
}

/// Remembers what the other node is called, until the connection ends.
pub async fn learn_theirs(node: &Node, connection: &Connection) {
    let other = connection.remote_id();
    while let Ok(mut stream) = connection.accept_uni().await {
        let Ok(name) = stream.read_to_end(MOST_BYTES).await else { continue };
        let name = clean(&String::from_utf8_lossy(&name), other);
        let before = node.name_of(other);
        match node.ledger.rename(other, &name) {
            Ok(true) => info!("{before} is now called {name}"),
            Ok(false) => {}
            Err(error) => warn!("cannot remember that {before} is now {name}: {error:#}"),
        }
    }
}

/// Names are chosen by other people, so they may hold anything, or nothing.
pub fn clean(name: &str, id: NodeId) -> String {
    let name: String = printable(name).trim().chars().take(LONGEST_NAME).collect();
    if name.is_empty() { fingerprint(id) } else { name }
}

/// Checks the name that our owner wants to give to this machine.
pub fn check(name: &str) -> Result<String> {
    let name = printable(name).trim().to_owned();
    ensure!(!name.is_empty(), "write a name that others can read, such as \"office pc\"");
    let length = name.chars().count();
    ensure!(
        length <= LONGEST_NAME,
        "this name has {length} characters: write one with {LONGEST_NAME} at most"
    );
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::round::tests::someone;

    #[test]
    fn a_node_without_a_name_is_called_by_its_fingerprint() {
        let id = someone(1);
        assert_eq!(clean("laptop", id), "laptop");
        assert_eq!(clean("", id), fingerprint(id));
        assert_eq!(clean(" \n ", id), fingerprint(id));
    }

    #[test]
    fn an_owner_hears_what_is_wrong_with_a_name() {
        assert_eq!(check(" office pc\n").unwrap(), "office pc");
        assert_eq!(check(&"è".repeat(40)).unwrap().len(), 80);
        let too_long = check(&"è".repeat(41)).unwrap_err().to_string();
        assert!(too_long.contains("has 41 characters: write one with 40 at most"), "{too_long}");
        for nothing in ["", " \t", "\x1b"] {
            assert!(check(nothing).unwrap_err().to_string().contains("such as"), "{nothing:?}");
        }
    }
}
