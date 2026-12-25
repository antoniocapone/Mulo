//! What the owner can ask of a running node.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::desktop;
use crate::jobs;
use crate::ledger::TrustedNode;
use crate::libraries::LibraryName;
use crate::net::{self, fingerprint};
use crate::node::Node;
use crate::progress::End;
use crate::settings::Changes;
use crate::status::{self, PeerState, Wish};

#[derive(Debug, Serialize, Deserialize)]
pub enum Request {
    /// Say where the page is, for someone who is about to open it.
    OpenPage,
    /// Start a job, which goes on even if whoever asked for it leaves.
    Submit {
        manifest: PathBuf,
        /// If this is missing, they go next to the manifest.
        results: Option<PathBuf>,
        /// Whether to show how it goes, until it ends.
        follow: bool,
    },
    ShowJobs,
    Cancel {
        job: u32,
    },
    /// Go on with a job that has ended.
    Resume {
        job: u32,
        /// The same as when a job is submitted.
        follow: bool,
    },
    /// Show the folder with the results of a job on the screen.
    OpenResults {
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
        Request::OpenPage => vec![node.page_address()],
        Request::Submit { manifest, results, follow } => {
            let job = jobs::start(node, &manifest, results.as_deref())?;
            if follow {
                return show_until_the_end(&job, listener).await;
            }
            vec![format!("job {} has started", job.number)]
        }
        Request::ShowJobs => show_jobs(node),
        Request::Cancel { job } => cancel(node, job).await?,
        Request::Resume { job, follow } => {
            let job = jobs::resume(node, job)?;
            if follow {
                return show_until_the_end(&job, listener).await;
            }
            vec![format!("job {} goes on", job.number)]
        }
        Request::OpenResults { job } => open_results(node, job).await?,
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

/// Does what was asked, and returns the whole answer.
pub async fn answer(node: &Arc<Node>, request: Request) -> Result<Vec<String>> {
    let (listener, mut answer) = mpsc::channel(100);
    let node = node.clone();
    let work = tokio::spawn(async move { carry_out(&node, request, &listener).await });
    let mut lines = Vec::new();
    while let Some(line) = answer.recv().await {
        lines.push(line);
    }
    work.await??;
    Ok(lines)
}

async fn show_until_the_end(job: &jobs::Job, listener: &mpsc::Sender<String>) -> Result<()> {
    let number = job.number;
    listener
        .send(format!(
            "job {number} goes on even if you close this terminal: \"mulo cancel {number}\" \
             stops it"
        ))
        .await?;
    let resume = format!("\"mulo resume {number}\" goes on from where it stopped");
    match job.progress.follow(listener).await {
        End::Done => Ok(()),
        End::Failed(reason) => bail!("{reason}\n\nOnce this is solved, {resume}."),
        End::Cancelled => bail!("the job was cancelled: {resume}"),
        End::Interrupted => bail!("the node is closing: the job goes on when it starts again"),
    }
}

fn show_jobs(node: &Node) -> Vec<String> {
    let jobs = node.jobs.list();
    if jobs.is_empty() {
        return vec!["No job was sent yet.".into()];
    }
    let show = |job: &Arc<jobs::Job>| {
        let (number, name) = (job.number, &job.manifest.job.name);
        let title = format!("{number:>3}  {name:<20} {}", job.describe());
        let results = job.results.exists().then(|| format!("{:26}{}", "", job.results.display()));
        [Some(title), results].into_iter().flatten()
    };
    let mut lines: Vec<String> = jobs.iter().flat_map(show).collect();
    if jobs.iter().any(|job| job.has_ended() && !job.is_done()) {
        lines.push(
            "\nTo go on with a job that failed or was cancelled, run \"mulo resume NUMBER\"."
                .into(),
        );
    }
    lines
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
    Ok(vec![
        format!("Job {number}, {name}, is cancelled.{results}"),
        format!("If you change your mind, run \"mulo resume {number}\"."),
    ])
}

async fn open_results(node: &Node, job: u32) -> Result<Vec<String>> {
    let folder = node.jobs.find(job)?.results.display().to_string();
    let answer = format!("the results are in {folder}");
    desktop::open(&folder).await.context(answer.clone())?;
    Ok(vec![answer])
}

fn show_peers(node: &Node) -> Result<Vec<String>> {
    let show = |name: &str, code: &str, state: &str| format!("{name:<20} {code}  {state}");
    let own_code = fingerprint(node.id);
    let mut lines = vec![show(&node.name, &own_code, "this node")];

    let peers = status::peers(node)?;
    for peer in &peers {
        let state = match &peer.state {
            PeerState::Connected => "trusted, connected".into(),
            PeerState::Waiting => format!(
                "trusted, but it does not trust this node yet: run \"mulo trust {own_code}\" there"
            ),
            PeerState::Unreachable(reason) => format!("trusted, but {reason}"),
            PeerState::Away => "trusted, but not around".into(),
            PeerState::Stranger => "not trusted".into(),
            PeerState::Asking => "not trusted, but it trusts this node".into(),
        };
        let wrong_results = match peer.wrong {
            0 => String::new(),
            count => format!(", wrong results so far: {count}"),
        };
        lines.push(show(&peer.name, &peer.fingerprint, &(state + &wrong_results)));
    }

    if peers.iter().any(|peer| !peer.is_trusted) {
        lines.push(
            "\nTo trust a node, check that \"mulo peers\" shows the same fingerprint on that \
             machine, and run \"mulo trust FINGERPRINT\"."
                .into(),
        );
    } else if peers.iter().all(|peer| peer.state.is_out_of_reach()) {
        lines.push(format!(
            "\nNo other node can be reached. If one is running, run this there, with the IP \
             address of this machine:\n\
             mulo trust {} --address IP:{}",
            node.id,
            node.network.port()
        ));
    }
    Ok(lines)
}

fn trust(node: &Node, other: &str, address: Option<SocketAddr>) -> Result<Vec<String>> {
    let neighbours = node.network.neighbours.list();
    let around = neighbours.keys().copied().chain(node.network.asking.list());
    let id = net::find(other, around)?;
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
    let mut lines = vec![
        "This node lends:".into(),
        format!("  CPUs       {} of {}", lent.cpus, machine.cpus),
        format!("  memory     {} of {}GB", lent.memory, machine.memory.0 >> 30),
        format!("  GPU        {gpu}"),
        format!("  hours      {}", lent.hours),
        format!("  longest    {} for one work unit", lent.longest_unit),
        format!("  cache      {} of disk for the files of jobs", lent.cache),
        format!(
            "  libraries  {}",
            match list(&lent.libraries, ", ").as_str() {
                "" => "none, besides those in its images".into(),
                names => format!("{names}, if a job brings them"),
            }
        ),
    ];
    for Wish { name, libraries } in status::wishes(node)? {
        lines.push(format!(
            "\n{name} would like to bring {}. To allow it, run \"mulo share --allow {}\"",
            list(&libraries, " and "),
            list(&libraries, " ")
        ));
    }
    Ok(lines)
}

fn list<'a>(names: impl IntoIterator<Item = &'a LibraryName>, separator: &str) -> String {
    names.into_iter().map(ToString::to_string).collect::<Vec<_>>().join(separator)
}

fn show_credits(node: &Node) -> Result<Vec<String>> {
    let titles = ["did for us", "used here", "signed for", "share"];
    let mut lines = vec![format!(
        "{:<20} {:>12} {:>12} {:>12} {:>7}",
        "", titles[0], titles[1], titles[2], titles[3]
    )];
    let peers = status::peers(node)?.into_iter();
    for peer in peers.filter(|peer| peer.is_trusted) {
        lines.push(format!(
            "{:<20} {:>12.0} {:>12.0} {:>12.0} {:>6.0}%",
            peer.name,
            peer.received,
            peer.given,
            peer.signed,
            100.0 * peer.share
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
