//! What the owner can ask of a running node.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

use crate::ledger::TrustedNode;
use crate::merit;
use crate::net::{self, fingerprint};
use crate::node::Node;
use crate::progress::Progress;
use crate::settings::Changes;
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
    /// Change what this node lends, if anything is to be changed, and show it.
    Share(Changes),
    ShowCredits,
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
        Request::Share(changes) => share(&node, &changes, &reply),
        Request::ShowCredits => show_credits(&node, &reply),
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
        let wrong_results = match node.ledger.history(other.id)?.wrong {
            0 => String::new(),
            count => format!(", wrong results so far: {count}"),
        };
        show(&other.name, other.id, &(state + &wrong_results));
    }
    for (id, neighbour) in &neighbours {
        show(&neighbour.name, *id, "not trusted");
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
    let name = neighbours.get(&id).map_or_else(|| fingerprint(id), |other| other.name.clone());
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

fn share(node: &Node, changes: &Changes, reply: &Progress) -> Result<()> {
    let (lent, machine) = (node.share(changes)?, &node.machine);
    let gpu = match &machine.gpu {
        Ok(name) if lent.gpu => name.clone(),
        Ok(_) => "no".into(),
        Err(reason) => format!("{reason:#}"),
    };
    reply.tell("This node lends:".into());
    reply.tell(format!("  CPUs     {} of {}", lent.cpus, machine.cpus));
    reply.tell(format!("  memory   {} of {}GB", lent.memory, machine.memory.0 >> 30));
    reply.tell(format!("  GPU      {gpu}"));
    reply.tell(format!("  hours    {}", lent.hours));
    reply.tell(format!("  longest  {} for one work unit", lent.longest_unit));
    reply.tell(format!("  cache    {} of disk for the files of jobs", lent.cache));
    Ok(())
}

fn show_credits(node: &Node, reply: &Progress) -> Result<()> {
    let others = node.ledger.trusted_nodes()?;
    let histories = others.iter().map(|other| Ok((other.id, node.ledger.history(other.id)?)));
    let histories: BTreeMap<_, _> = histories.collect::<Result<_>>()?;
    let shares = merit::shares(&histories.iter().map(|(id, known)| (*id, known.debt())).collect());

    let titles = ["did for us", "used here", "signed for", "share"];
    reply.tell(format!(
        "{:<20} {:>12} {:>12} {:>12} {:>7}",
        "", titles[0], titles[1], titles[2], titles[3]
    ));
    for other in &others {
        reply.tell(format!(
            "{:<20} {:>12.0} {:>12.0} {:>12.0} {:>6.0}%",
            other.name,
            histories[&other.id].received,
            histories[&other.id].given,
            node.ledger.signed_for_by(other.id)?,
            100.0 * shares[&other.id]
        ));
    }
    reply.tell(
        "\nThe numbers are credits: one is the work of a billion multiplications.\n\
         used here:  what this machine did for the node\n\
         signed for: how much of it the node has accepted\n\
         share:      its part of this machine when all of them want it"
            .into(),
    );
    Ok(())
}
