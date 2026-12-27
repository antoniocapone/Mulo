//! What the owner can ask of a running node.

use std::collections::BTreeSet;
use std::iter;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::availability::on_the_clock;
use crate::desktop;
use crate::job::Manifest;
use crate::jobs;
use crate::ledger::TrustedNode;
use crate::libraries::LibraryName;
use crate::log;
use crate::metrics::{self, Table};
use crate::net::{self, NodeId, fingerprint};
use crate::new_job;
use crate::node::Node;
use crate::progress::End;
use crate::recipe::{self, Comparison};
use crate::settings::{Changes, Settings};
use crate::status::{self, PeerState, Wish};

#[derive(Debug, Serialize, Deserialize)]
pub enum Request {
    /// Say where the page is, for someone who is about to open it.
    OpenPage,
    /// Make a folder with a job for our owner to change, and say where its
    /// manifest is.
    NewJob {
        folder: PathBuf,
    },
    /// Show the folder with the files of a job on the screen.
    OpenFiles {
        manifest: PathBuf,
    },
    /// Start some jobs, which go on even if whoever asked for them leaves.
    Submit {
        /// In this order, so that each can use what those before it make.
        manifests: Vec<PathBuf>,
        /// If this is missing, they go next to the manifest. Two jobs cannot have
        /// the same place.
        results: Option<PathBuf>,
        /// The only machines that may work on it, by name or by fingerprint.
        /// If there are none, all may.
        #[serde(default)]
        on: Vec<String>,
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
        /// The same as when a job is submitted. If this is missing, the
        /// machines stay those that were chosen before.
        on: Option<Vec<String>>,
        follow: bool,
    },
    /// Show the folder with the results of a job on the screen.
    OpenResults {
        job: u32,
    },
    /// Show how good the results of a job are, as its script says, or compare
    /// what several jobs have arrived at.
    ShowMetrics {
        jobs: Vec<u32>,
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
    /// Change what others call this machine.
    Rename {
        name: String,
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
        Request::NewJob { folder } => vec![new_job::make(&folder)?.display().to_string()],
        Request::OpenFiles { manifest } => open_files(&manifest).await?,
        Request::Submit { manifests, results, on, follow } => {
            let jobs = submit(node, &manifests, results.as_deref(), &on)?;
            if follow {
                for job in &jobs {
                    show_until_the_end(job, listener).await?;
                }
                return Ok(());
            }
            jobs.iter().map(|job| format!("job {} has started", job.number)).collect()
        }
        Request::ShowJobs => show_jobs(node),
        Request::Cancel { job } => cancel(node, job).await?,
        Request::Resume { job, on, follow } => {
            let only_on = on.map(|on| find_workers(node, &on)).transpose()?;
            let job = jobs::resume(node, job, only_on)?;
            if follow {
                return show_until_the_end(&job, listener).await;
            }
            vec![format!("job {} goes on", job.number)]
        }
        Request::OpenResults { job } => open_results(node, job).await?,
        Request::ShowMetrics { jobs } => show_metrics(node, &jobs).await?,
        Request::ShowPeers => show_peers(node)?,
        Request::Trust { node: other, address } => trust(node, &other, address)?,
        Request::Distrust { node: other } => distrust(node, &other)?,
        Request::Rename { name } => {
            vec![format!("Others see this machine as \"{}\" from now on.", node.rename(&name)?)]
        }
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

/// Starts these jobs, one after the other.
fn submit(
    node: &Arc<Node>,
    manifests: &[PathBuf],
    results: Option<&Path>,
    on: &[String],
) -> Result<Vec<Arc<jobs::Job>>> {
    let only_on = find_workers(node, on)?;
    if manifests.len() > 1 {
        ensure!(results.is_none(), "each job needs a folder of its own: send them one at a time");
        // Better to know of a mistake before the first of them has started.
        manifests.iter().try_for_each(|manifest| Manifest::read(manifest).map(drop))?;
    }
    let start = |manifest: &PathBuf| jobs::start(node, manifest, results, only_on.clone());
    manifests.iter().map(start).collect()
}

/// Finds the machines that our owner has chosen for a job. They can be this one
/// and those that we trust.
fn find_workers(node: &Node, chosen: &[String]) -> Result<BTreeSet<NodeId>> {
    let trusted = node.ledger.trusted_nodes()?.into_iter().map(|other| (other.id, other.name));
    let known: Vec<_> = iter::once((node.id, node.name())).chain(trusted).collect();
    chosen.iter().map(|text| find_worker(text, &known)).collect()
}

/// Finds a machine by its name, or by its fingerprint if others are called the
/// same.
fn find_worker(text: &str, known: &[(NodeId, String)]) -> Result<NodeId> {
    let is_meant = |(id, name): &&(NodeId, String)| {
        name.eq_ignore_ascii_case(text) || fingerprint(*id).eq_ignore_ascii_case(text)
    };
    let found: Vec<NodeId> = known.iter().filter(is_meant).map(|(id, _)| *id).collect();
    match found.as_slice() {
        [id] => Ok(*id),
        [] => {
            let names: Vec<&str> = known.iter().map(|(_, name)| name.as_str()).collect();
            bail!("you trust no machine called \"{text}\": you can choose {}", names.join(" or "))
        }
        several => {
            let fingerprints: Vec<String> = several.iter().copied().map(fingerprint).collect();
            bail!(
                "{} machines are called \"{text}\": write the fingerprint of the one that you \
                 mean, {}, or run \"mulo rename\" on one of them",
                several.len(),
                fingerprints.join(" or ")
            )
        }
    }
}

async fn show_until_the_end(job: &jobs::Job, listener: &mpsc::Sender<String>) -> Result<()> {
    let number = job.number;
    listener
        .send(format!(
            "job {number} goes on even if you close this terminal: \"mulo cancel {number}\" \
             stops it"
        ))
        .await?;
    listener
        .send(format!("what it says is also in {}", log::place(&job.results).display()))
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
    let below = |text: String| format!("{:26}{text}", "");
    let show = |job: &Arc<jobs::Job>| {
        let (number, name) = (job.number, &job.manifest.job.name);
        let time = job.time_left().map_or_else(String::new, |time| format!(", {time} left"));
        let title = format!("{number:>3}  {name:<20} {}{time}", job.describe());
        let chosen = (!job.only_on.is_empty())
            .then(|| below(format!("only on {}", node.names_of(&job.only_on).join(" and "))));
        let best = job.progress.report().best.clone();
        let best = best.map(|best| below(format!("best: {best}")));
        // A job that has left no results may still have said something.
        let mut places = [job.results.clone(), log::place(&job.results)].into_iter();
        let place = places.find(|place| place.exists());
        let place = place.map(|place| below(place.display().to_string()));
        [Some(title), chosen, best, place].into_iter().flatten()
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

async fn open_files(manifest: &Path) -> Result<Vec<String>> {
    ensure!(Manifest::seems_to_be(manifest), "{} is not a job", manifest.display());
    let folder = manifest.parent().context("a file is always in a folder")?.display().to_string();
    desktop::open(&folder).await?;
    Ok(vec![format!("the files are in {folder}")])
}

async fn open_results(node: &Node, job: u32) -> Result<Vec<String>> {
    let folder = node.jobs.find(job)?.results.display().to_string();
    let answer = format!("the results are in {folder}");
    desktop::open(&folder).await.context(answer.clone())?;
    Ok(vec![answer])
}

async fn show_metrics(node: &Node, numbers: &[u32]) -> Result<Vec<String>> {
    let is_alone = numbers.len() == 1;
    let read = if is_alone { metrics::read } else { metrics::compare };
    let table = read_metrics(node, numbers, read).await?;
    for number in numbers {
        ensure!(
            table.rows.iter().any(|row| row.job == *number),
            "job {number} has left no metrics yet. Its script can write them to /out/metrics.json, \
             for example {{\"loss\": 0.12}}"
        );
    }
    let mut lines = metrics::describe(&table);
    if !is_alone && table.rows.iter().any(|row| row.round.is_some()) {
        lines.push(String::new());
        lines.push(
            "Of a training, this is the best round, or the last if it does not look for the best. \
             To see all rounds, ask for one job at a time."
                .into(),
        );
    }
    for Comparison { title, changes } in compare_recipes(node, numbers).await? {
        lines.push(format!("\n{title}"));
        lines.extend(changes.into_iter().map(|change| format!("  {change}")));
    }
    Ok(lines)
}

/// What changes from each of these jobs to the next.
pub async fn compare_recipes(node: &Node, numbers: &[u32]) -> Result<Vec<Comparison>> {
    let jobs = find_jobs(node, numbers)?;
    let compare = move || {
        let pairs = jobs.array_windows().filter(|[one, other]| one.number != other.number);
        pairs.map(|[one, other]| recipe::compare(one, other)).collect()
    };
    Ok(tokio::task::spawn_blocking(compare).await?)
}

/// The metrics that all units of these jobs have left so far.
pub async fn metrics_of(node: &Node, numbers: &[u32]) -> Result<Table> {
    read_metrics(node, numbers, metrics::read).await
}

async fn read_metrics(
    node: &Node,
    numbers: &[u32],
    read: fn(&[Arc<jobs::Job>]) -> Table,
) -> Result<Table> {
    let jobs = find_jobs(node, numbers)?;
    // There may be thousands of files to read.
    Ok(tokio::task::spawn_blocking(move || read(&jobs)).await?)
}

fn find_jobs(node: &Node, numbers: &[u32]) -> Result<Vec<Arc<jobs::Job>>> {
    numbers.iter().map(|job| node.jobs.find(*job)).collect()
}

fn show_peers(node: &Node) -> Result<Vec<String>> {
    let show = |name: &str, code: &str, state: &str| format!("{name:<20} {code}  {state}");
    let own_code = fingerprint(node.id);
    let mut lines = vec![show(&node.name(), &own_code, "this node")];

    let peers = status::peers(node)?;
    for peer in &peers {
        let state = match &peer.state {
            PeerState::Connected { until: None } => "trusted, connected".into(),
            PeerState::Connected { until: Some(time) } => {
                format!("trusted, connected, lent until {time}")
            }
            PeerState::Resting => "trusted, connected, not lent at the moment".into(),
            PeerState::Waiting => format!(
                "trusted, but it does not trust this node yet: run \"mulo trust {own_code}\" there"
            ),
            PeerState::Incompatible => {
                "trusted, but it has another version of Mulo: update both machines".into()
            }
            PeerState::Unreachable { why } => format!("trusted, but {why}"),
            PeerState::Away => "trusted, but not around".into(),
            PeerState::Stranger => "not trusted".into(),
            PeerState::Asking => "not trusted, but it trusts this node".into(),
        };
        let sending = peer.sending.as_ref().map(|speed| format!("{speed} to it"));
        let receiving = peer.receiving.as_ref().map(|speed| format!("{speed} from it"));
        let wrong = (peer.wrong > 0).then(|| format!("wrong results so far: {}", peer.wrong));
        let waking = peer.can_be_woken.then(|| "a job will wake it if it is asleep".into());
        let all = [Some(state), waking, sending, receiving, wrong].into_iter().flatten();
        let all: Vec<String> = all.collect();
        lines.push(show(&peer.name, &peer.fingerprint, &all.join(", ")));
    }

    if peers.iter().any(|peer| !peer.is_trusted) {
        lines.push(
            "\nTo trust a node, check that \"mulo peers\" shows the same fingerprint on that \
             machine, and run \"mulo trust FINGERPRINT\"."
                .into(),
        );
    } else if peers.iter().all(|peer| peer.state.is_out_of_reach() && !peer.can_be_woken) {
        lines.push(format!(
            "\nNo other node can be reached. If one is running, run this there, with the IP \
             address of this machine:\n\
             mulo trust {} --address IP:{}\n\
             If nothing changes, do the opposite: run \"mulo peers\" there, and here the command \
             that it shows.",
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
    node.ledger.trust(&TrustedNode { id, name: name.clone(), address, waking: None })?;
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
        format!("  hours      {}", describe_hours(&lent)),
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
    if machine.has_battery {
        let end = node.queue.end_on_battery(&lent);
        lines.insert(5, format!("  battery    {}", describe_battery(&lent, end)));
    }
    if lent.wake {
        lines.push(format!("  asleep     {}", describe_waking(node)));
    }
    if lent.stop_at.is_some() {
        let lend_again = format!("mulo share --hours {}", lent.hours);
        lines.push(format!("\nIf you change your mind, run \"{lend_again}\"."));
    }
    for Wish { name, libraries } in status::wishes(node)? {
        lines.push(format!(
            "\n{name} would like to bring {}. To allow it, run \"mulo share --allow {}\"",
            list(&libraries, " and "),
            list(&libraries, " ")
        ));
    }
    Ok(lines)
}

fn describe_hours(lent: &Settings) -> String {
    match lent.stop_at {
        None => lent.hours.to_string(),
        Some(time) if time <= Local::now() => {
            format!("{}, but you have taken the machine back", lent.hours)
        }
        Some(time) => format!("{}, but only until {}", lent.hours, on_the_clock(time)),
    }
}

fn describe_battery(lent: &Settings, end_on_battery: Option<DateTime<Local>>) -> String {
    match end_on_battery {
        _ if lent.on_battery => "others may use this machine even while it runs on it".into(),
        None => "others may use this machine only while it is plugged in".into(),
        Some(time) if time <= Local::now() => {
            "in use, so others cannot use this machine until you plug it in".into()
        }
        Some(time) => {
            format!("in use, so others have to stop at {}", on_the_clock(time))
        }
    }
}

/// What happens while this machine is asleep, if its owner lets others wake it.
fn describe_waking(node: &Node) -> String {
    let cards = node.network.wired_cards();
    match cards.first() {
        None => {
            "others may wake this machine, but only through a network cable, and it has none".into()
        }
        Some(_) if cards.iter().any(|card| card.can_wake) => {
            "others wake this machine when they have a job for it".into()
        }
        Some(card) => format!(
            "others may wake this machine, but its network card, {}, is not set up for it: the \
             guide says how, in docs/share.md",
            card.name
        ),
    }
}

fn list<'a>(names: impl IntoIterator<Item = &'a LibraryName>, separator: &str) -> String {
    names.into_iter().map(ToString::to_string).collect::<Vec<_>>().join(separator)
}

const ABOUT_CREDITS: &str = "
The numbers are credits: one is the work of a billion multiplications.
used here:   what this machine did for the node
signed for:  how much of it the node has accepted
friends owe: what the others that you trust still owe it. Half of this counts
             here too, up to half of what this machine owes them
share:       its part of this machine when all of them want it";

fn show_credits(node: &Node) -> Result<Vec<String>> {
    let titles = ["did for us", "used here", "signed for", "friends owe", "share"];
    let mut lines = vec![format!(
        "{:<20} {:>12} {:>12} {:>12} {:>12} {:>7}",
        "", titles[0], titles[1], titles[2], titles[3], titles[4]
    )];
    let mut doubts = Vec::new();
    for peer in status::peers(node)?.into_iter().filter(|peer| peer.is_trusted) {
        lines.push(format!(
            "{:<20} {:>12.0} {:>12.0} {:>12.0} {:>12.0} {:>6.0}%",
            peer.name,
            peer.received,
            peer.given,
            peer.signed,
            peer.owed_by_friends,
            100.0 * peer.share
        ));
        doubts.extend(peer.doubt.map(|why| describe_doubt(&peer.name, &peer.fingerprint, &why)));
    }
    lines.push(ABOUT_CREDITS.into());
    lines.extend(doubts);
    Ok(lines)
}

fn describe_doubt(name: &str, code: &str, why: &str) -> String {
    format!(
        "\nThe receipts of {name} make no sense: {why}. Until they do, its work for the others \
         that you trust does not count here, and neither does theirs for it. If there is a good \
         reason, such as an old copy of its folder, run \"mulo distrust {code}\" and then \
         \"mulo trust {code}\" to start again."
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::round::tests::someone;

    #[test]
    fn a_machine_is_found_by_its_name_or_by_its_fingerprint() {
        let known = [(someone(1), "laptop".into()), (someone(2), "Work PC".into())];
        for text in ["Work PC", "work pc", &fingerprint(someone(2))] {
            assert_eq!(find_worker(text, &known).unwrap(), someone(2));
        }
        let error = find_worker("tablet", &known).unwrap_err().to_string();
        let advice = "no machine called \"tablet\": you can choose laptop or Work PC";
        assert!(error.contains(advice), "{error}");
    }

    #[test]
    fn machines_with_the_same_name_are_told_apart_by_their_fingerprints() {
        let known = [1, 2, 3].map(|number| (someone(number), "pc".to_owned()));
        let error = find_worker("pc", &known[1..]).unwrap_err().to_string();
        let [two, three] = [2, 3].map(|number| fingerprint(someone(number)));
        assert!(error.contains(&format!("you mean, {two} or {three}")), "{error}");
        assert_eq!(find_worker(&three, &known).unwrap(), someone(3));
    }
}
