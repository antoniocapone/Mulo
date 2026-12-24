//! What the owner can ask of a running node.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::jobs;
use crate::ledger::TrustedNode;
use crate::merit;
use crate::net::{self, fingerprint};
use crate::node::Node;
use crate::progress::End;
use crate::settings::Changes;

#[derive(Debug, Serialize, Deserialize)]
pub enum Request {
    /// Start a job, and show how it goes until it ends. It goes on even if
    /// whoever asked for it leaves.
    Submit {
        manifest: PathBuf,
        /// If this is missing, they go next to the manifest.
        results: Option<PathBuf>,
    },
    ShowJobs,
    Cancel {
        job: u32,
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

/// Does what was asked. The answer goes to `listener`, line by line.
pub async fn carry_out(
    node: &Arc<Node>,
    request: Request,
    listener: &mpsc::Sender<String>,
) -> Result<()> {
    let answer = match request {
        Request::Submit { manifest, results } => {
            let job = jobs::start(node, &manifest, results.as_deref())?;
            return follow(&job, listener).await;
        }
        Request::ShowJobs => show_jobs(node),
        Request::Cancel { job } => cancel(node, job).await?,
        Request::ShowPeers => show_peers(node)?,
        Request::Trust { node: other, address } => trust(node, &other, address)?,
        Request::Distrust { node: other } => distrust(node, &other)?,
        Request::Share(changes) => share(node, &changes)?,
        Request::ShowCredits => show_credits(node)?,
    };
    for line in answer {
        listener.send(line).await?;
    }
    Ok(())
}

async fn follow(job: &jobs::Job, listener: &mpsc::Sender<String>) -> Result<()> {
    let number = job.number;
    listener
        .send(format!(
            "job {number} goes on even if you close this terminal: \"mulo cancel {number}\" \
             stops it"
        ))
        .await?;
    match job.progress.follow(listener).await {
        End::Done => Ok(()),
        End::Failed(reason) => bail!(reason),
        End::Cancelled => bail!("the job was cancelled"),
    }
}

fn show_jobs(node: &Node) -> Vec<String> {
    let jobs = node.jobs.list();
    if jobs.is_empty() {
        return vec!["No job was sent since this node has started.".into()];
    }
    let show = |job: &Arc<jobs::Job>| {
        let (number, name) = (job.number, &job.manifest.job.name);
        let title = format!("{number:>3}  {name:<20} {}", job.describe());
        let results = job.results.exists().then(|| format!("{:26}{}", "", job.results.display()));
        [Some(title), results].into_iter().flatten()
    };
    jobs.iter().flat_map(show).collect()
}

async fn cancel(node: &Node, job: u32) -> Result<Vec<String>> {
    let job = node.jobs.find(job)?;
    let (number, name) = (job.number, &job.manifest.job.name);
    ensure!(!job.has_ended(), "job {number}, {name}, has already ended: {}", job.describe());
    job.cancel();
    job.progress.wait_for_the_end().await;
    let results = match job.results.exists() {
        true => format!(" The results that were ready are in {}", job.results.display()),
        false => String::new(),
    };
    Ok(vec![format!("Job {number}, {name}, is cancelled.{results}")])
}

fn show_peers(node: &Node) -> Result<Vec<String>> {
    let show = |name: &str, id, state: &str| format!("{name:<20} {}  {state}", fingerprint(id));
    let mut lines = vec![show(&node.name, node.id, "this node")];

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
        lines.push(show(&other.name, other.id, &(state + &wrong_results)));
    }
    for (id, neighbour) in &neighbours {
        lines.push(show(&neighbour.name, *id, "not trusted"));
    }
    if !neighbours.is_empty() {
        lines.push(
            "\nTo trust a node, check that \"mulo peers\" shows the same fingerprint on that \
             machine, and run \"mulo trust FINGERPRINT\"."
                .into(),
        );
    } else if connected.is_empty() {
        lines.push(format!(
            "\nNo other node is around. If one is running but does not appear, run this there, \
             with the IP address of this machine:\n\
             mulo trust {} --address IP:{}",
            node.id,
            node.network.port()
        ));
    }
    Ok(lines)
}

fn trust(node: &Node, other: &str, address: Option<SocketAddr>) -> Result<Vec<String>> {
    let neighbours = node.network.neighbours.list();
    let id = net::find(other, neighbours.keys().copied())?;
    ensure!(id != node.id, "this is the fingerprint of this node itself");
    let name = neighbours.get(&id).map_or_else(|| fingerprint(id), |other| other.name.clone());
    node.ledger.trust(&TrustedNode { id, name: name.clone(), address })?;
    node.network.trust_has_changed();
    Ok(vec![format!(
        "{name} is trusted. If you have not done it yet, run \"mulo trust {}\" there too.",
        fingerprint(node.id)
    )])
}

fn distrust(node: &Node, other: &str) -> Result<Vec<String>> {
    let trusted = node.ledger.trusted_nodes()?;
    let id = net::find(other, trusted.iter().map(|trusted| trusted.id))?;
    let name = node.name_of(id);
    node.ledger.distrust(id)?;
    node.network.trust_has_changed();
    Ok(vec![format!("{name} is no longer trusted.")])
}

fn share(node: &Node, changes: &Changes) -> Result<Vec<String>> {
    let (lent, machine) = (node.share(changes)?, &node.machine);
    let gpu = match &machine.gpu {
        Ok(name) if lent.gpu => name.clone(),
        Ok(_) => "no".into(),
        Err(reason) => format!("{reason:#}"),
    };
    Ok(vec![
        "This node lends:".into(),
        format!("  CPUs     {} of {}", lent.cpus, machine.cpus),
        format!("  memory   {} of {}GB", lent.memory, machine.memory.0 >> 30),
        format!("  GPU      {gpu}"),
        format!("  hours    {}", lent.hours),
        format!("  longest  {} for one work unit", lent.longest_unit),
        format!("  cache    {} of disk for the files of jobs", lent.cache),
    ])
}

fn show_credits(node: &Node) -> Result<Vec<String>> {
    let others = node.ledger.trusted_nodes()?;
    let histories = others.iter().map(|other| Ok((other.id, node.ledger.history(other.id)?)));
    let histories: BTreeMap<_, _> = histories.collect::<Result<_>>()?;
    let shares = merit::shares(&histories.iter().map(|(id, known)| (*id, known.debt())).collect());

    let titles = ["did for us", "used here", "signed for", "share"];
    let mut lines = vec![format!(
        "{:<20} {:>12} {:>12} {:>12} {:>7}",
        "", titles[0], titles[1], titles[2], titles[3]
    )];
    for other in &others {
        lines.push(format!(
            "{:<20} {:>12.0} {:>12.0} {:>12.0} {:>6.0}%",
            other.name,
            histories[&other.id].received,
            histories[&other.id].given,
            node.ledger.signed_for_by(other.id)?,
            100.0 * shares[&other.id]
        ));
    }
    lines.push(
        "\nThe numbers are credits: one is the work of a billion multiplications.\n\
         used here:  what this machine did for the node\n\
         signed for: how much of it the node has accepted\n\
         share:      its part of this machine when all of them want it"
            .into(),
    );
    Ok(lines)
}
