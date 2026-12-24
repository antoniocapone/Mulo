//! What the owner can ask of a running node.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

use crate::ledger::TrustedNode;
use crate::net::{self, fingerprint};
use crate::node::Node;
use crate::progress::Progress;
use crate::submit;

#[derive(Debug, Serialize, Deserialize)]
pub enum Request {
    /// Run a job. It is cancelled if whoever asked for it leaves.
    Submit {
        manifest: PathBuf,
        results: PathBuf,
    },
    ShowPeers,
    Trust {
        /// A fingerprint, or a whole key.
        node: String,
        address: Option<SocketAddr>,
    },
    Distrust {
        node: String,
    },
}

/// Does what was asked. The answer goes to `reply`, line by line.
pub async fn carry_out(node: Arc<Node>, request: Request, reply: Progress) -> Result<()> {
    match request {
        Request::Submit { manifest, results } => {
            submit::run_job(node, &manifest, &results, reply).await
        }
        Request::ShowPeers => show_peers(&node, &reply),
        Request::Trust { node: other, address } => trust(&node, &other, address, &reply),
        Request::Distrust { node: other } => distrust(&node, &other, &reply),
    }
}

fn show_peers(node: &Node, reply: &Progress) -> Result<()> {
    let show = |name: &str, id, state: &str| {
        reply.tell(format!("{name:<20} {}  {state}", fingerprint(id)));
    };
    show(&node.name, node.id, "this node");

    let connected = node.network.connected();
    let mut neighbours = node.network.neighbours.list();
    for other in node.ledger.trusted_nodes()? {
        let is_near = neighbours.remove(&other.id).is_some();
        let state = match node.network.problem_with(other.id) {
            _ if connected.contains(&other.id) => "trusted, connected".to_owned(),
            Some(problem) if is_near || other.address.is_some() => {
                format!("trusted, but {problem}")
            }
            _ => "trusted, but not around".to_owned(),
        };
        let wrong_results = match node.ledger.reliability(other.id)? {
            (_, 0) => String::new(),
            (_, count) => format!(", wrong results so far: {count}"),
        };
        show(&other.name, other.id, &(state + &wrong_results));
    }
    for (id, name) in &neighbours {
        show(name, *id, "not trusted");
    }
    if !neighbours.is_empty() {
        reply.tell(
            "\nTo trust a node, check that \"mulo peers\" shows the same fingerprint on that \
             machine, and run \"mulo trust FINGERPRINT\"."
                .into(),
        );
    } else if connected.is_empty() {
        reply.tell(format!(
            "\nNo other node is around. If one is running but does not appear, run this there, \
             with the IP address of this machine:\n\
             mulo trust {} --address IP:{}",
            node.id,
            node.network.port()
        ));
    }
    Ok(())
}

fn trust(node: &Node, other: &str, address: Option<SocketAddr>, reply: &Progress) -> Result<()> {
    let neighbours = node.network.neighbours.list();
    let id = net::find(other, neighbours.keys().copied())?;
    ensure!(id != node.id, "this is the fingerprint of this node itself");
    let name = neighbours.get(&id).cloned().unwrap_or_else(|| fingerprint(id));
    node.ledger.trust(&TrustedNode { id, name: name.clone(), address })?;
    node.network.trust_has_changed();
    reply.tell(format!(
        "{name} is trusted. If you have not done it yet, run \"mulo trust {}\" there too.",
        fingerprint(node.id)
    ));
    Ok(())
}

fn distrust(node: &Node, other: &str, reply: &Progress) -> Result<()> {
    let trusted = node.ledger.trusted_nodes()?;
    let id = net::find(other, trusted.iter().map(|trusted| trusted.id))?;
    let name = node.name_of(id);
    node.ledger.distrust(id)?;
    node.network.trust_has_changed();
    reply.tell(format!("{name} is no longer trusted."));
    Ok(())
}
