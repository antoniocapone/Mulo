//! What the owner can ask of a running node.

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Local};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::availability::on_the_clock;
use crate::candidates::{self, Candidate, Candidates};
use crate::cleaning;
use crate::desktop;
use crate::job::Manifest;
use crate::job_settings::{self, JobSettings};
use crate::jobs::{self, Options};
use crate::leaving;
use crate::libraries::LibraryName;
use crate::load::Detail;
use crate::log;
use crate::metrics::{self, Table};
use crate::moving;
use crate::naming;
use crate::net::{self, NodeId, fingerprint, line};
use crate::new_job;
use crate::node::Node;
use crate::notes::{self, NoteChanges};
use crate::own_command;
use crate::precedence;
use crate::progress::End;
use crate::quantity::{Alone, Size};
use crate::ranking;
use crate::recipe::{self, Comparison};
use crate::settings::{Changes, Settings};
use crate::statistics;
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
    Submit(Submission),
    /// Say what each machine could do for a job, before it is submitted.
    ShowCandidates {
        manifest: PathBuf,
        /// The same as when it is submitted.
        units: Option<u32>,
        #[serde(default)]
        first: bool,
    },
    ShowJobs,
    /// Show only those that have all these words in their name, settings, note and so on.
    FindJobs {
        words: String,
    },
    /// Change what our owner has written about a job, if anything is to be changed, and show
    /// it.
    Annotate {
        job: u32,
        changes: NoteChanges,
    },
    /// Delete the results of these jobs to free space, except for their metrics. Unless our
    /// owner is sure, only say how much space they take. Without jobs, do so for all.
    Clean {
        jobs: Vec<u32>,
        is_sure: bool,
    },
    Cancel {
        job: u32,
    },
    /// Go on with a job that has ended.
    Resume {
        job: u32,
        /// The same as when a job is submitted. If one of these is missing, it stays
        /// as it was chosen before.
        on: Option<Vec<String>>,
        #[serde(default)]
        units: Option<u32>,
        follow: bool,
    },
    /// Let other machines work on a job from now on, while it goes on.
    Move {
        job: u32,
        /// The same as when a job is submitted.
        on: Vec<String>,
        /// Whether a job may begin again from nothing, if this is what it takes.
        #[serde(default)]
        start_again: bool,
    },
    /// Let a job come before all others from now on.
    PutFirst {
        job: u32,
    },
    /// Show the folder with the results of a job on the screen.
    OpenResults {
        job: u32,
    },
    /// Show what a script of a job prints, until the job ends. `control.rs` does this, and
    /// only for a terminal.
    Watch {
        job: u32,
        /// Which one, if several run at the same time. They are counted from 1.
        screen: Option<usize>,
    },
    /// Show how good the results of a job are, as its script says, or compare
    /// what several jobs have arrived at.
    ShowMetrics {
        jobs: Vec<u32>,
    },
    /// Compare all jobs that were sent with this manifest.
    ShowRanking {
        manifest: PathBuf,
    },
    ShowPeers,
    /// Test how fast the lines to these machines are, or to all that can be
    /// reached if there are none.
    TestLines {
        machines: Vec<String>,
    },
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
    /// Change what our owner calls another machine, which nobody else will know.
    Nickname {
        machine: String,
        /// If this is missing, it is called again as it calls itself.
        nickname: Option<String>,
    },
    /// Change what this node lends, if anything is to be changed, and show it.
    Share(Changes),
    ShowCredits,
    /// Choose a command that runs when a job ends. `control.rs` does this, and only for a
    /// terminal.
    Notify(own_command::Wish),
}

/// What our owner says when they send some jobs.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Submission {
    /// In this order, so that each can use what those before it make.
    pub manifests: Vec<PathBuf>,
    /// If this is missing, they go next to the manifest. Two jobs cannot have the same
    /// place.
    pub results: Option<PathBuf>,
    /// The only machines that may work on them, each as our owner calls it or by its
    /// fingerprint. If there are none, all may.
    #[serde(default)]
    pub on: Vec<String>,
    /// Into how many units to split each round, instead of those that the manifest says.
    /// With a single one, the job is whole.
    pub units: Option<u32>,
    /// Settings of the manifest that are to be others, each like `learning_rate=0.01`.
    #[serde(default)]
    pub set: Vec<String>,
    /// Settings with several values, each like `learning_rate=0.01,0.03`. Every combination
    /// of them gets a job of its own.
    #[serde(default)]
    pub tried: Vec<String>,
    /// Whether they come before all other jobs.
    #[serde(default)]
    pub first: bool,
    /// Whether to show how they go, until they end.
    #[serde(default)]
    pub follow: bool,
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
        Request::Submit(submission) => {
            let jobs = submit(node, &submission)?;
            // Whoever tries many settings wants to compare them, not to read what they say.
            if submission.follow && submission.tried.is_empty() {
                for job in &jobs {
                    show_until_the_end(job, listener).await?;
                }
                return Ok(());
            }
            describe_started(&jobs, &submission)
        }
        Request::ShowCandidates { manifest, units, first } => {
            show_candidates(node, &manifest, units, first).await?
        }
        Request::ShowJobs => show_jobs(node, ""),
        Request::FindJobs { words } => show_jobs(node, &words),
        Request::Annotate { job, changes } => annotate(node, job, &changes)?,
        Request::Clean { jobs, is_sure } => clean(node, &jobs, is_sure).await?,
        Request::Cancel { job } => cancel(node, job).await?,
        Request::Resume { job, on, units, follow } => {
            let only_on = on.map(|on| naming::find_workers(node, &on)).transpose()?;
            let job = jobs::resume(node, job, only_on, units)?;
            if follow {
                return show_until_the_end(&job, listener).await;
            }
            vec![format!("job {} goes on", job.number)]
        }
        Request::Move { job, on, start_again } => {
            let only_on = naming::find_workers(node, &on)?;
            moving::move_job(node, job, only_on, start_again).await?
        }
        Request::PutFirst { job } => precedence::put_first(&node.jobs, job)?,
        Request::OpenResults { job } => open_results(node, job).await?,
        Request::Watch { .. } | Request::Notify(_) => bail!("only a terminal can do this"),
        Request::ShowMetrics { jobs } => show_metrics(node, &jobs).await?,
        Request::ShowRanking { manifest } => ranking::describe(&ranking::of(node, &manifest)?),
        Request::ShowPeers => show_peers(node).await?,
        Request::TestLines { machines } => test_lines(node, &machines).await?,
        Request::Trust { node: other, address } => trust(node, &other, address)?,
        Request::Distrust { node: other } => distrust(node, &other)?,
        Request::Rename { name } => {
            vec![format!("Others see this machine as \"{}\" from now on.", node.rename(&name)?)]
        }
        Request::Nickname { machine, nickname } => {
            vec![naming::give_nickname(node, &machine, nickname.as_deref())?]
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
fn submit(node: &Arc<Node>, submission: &Submission) -> Result<Vec<Arc<jobs::Job>>> {
    let Submission { manifests, on, first, .. } = submission;
    let (results, units) = (submission.results.as_deref(), submission.units);
    let attempts = job_settings::combine(&submission.set, &submission.tried)?;
    let have_settings = !(submission.set.is_empty() && submission.tried.is_empty());
    ensure!(
        manifests.len() <= 1 || !have_settings,
        "the settings are those of one manifest: send the others by themselves"
    );
    if manifests.len() * attempts.len() > 1 {
        ensure!(results.is_none(), "each job needs a folder of its own: send them one at a time");
    }
    // Better to know of a mistake before the first of them has started.
    for (path, settings) in all_pairs(manifests, &attempts) {
        let manifest = Manifest::read_with(path, units, settings)?;
        if *first {
            precedence::check(&manifest)?;
        }
    }
    let precedence = if *first { precedence::next(&node.jobs) } else { 0 };
    let only_on = naming::find_workers(node, on)?;
    let start = |(manifest, settings): (&PathBuf, &JobSettings)| {
        let (only_on, settings) = (only_on.clone(), settings.clone());
        let options = Options { only_on, units, settings, precedence };
        let job = jobs::start(node, manifest, results, &options)?;
        precedence::bring_along(&node.jobs, &job)?;
        Ok(job)
    };
    all_pairs(manifests, &attempts).map(start).collect()
}

/// Each manifest with each of these settings.
fn all_pairs<'a>(
    manifests: &'a [PathBuf],
    attempts: &'a [JobSettings],
) -> impl Iterator<Item = (&'a PathBuf, &'a JobSettings)> {
    let with_all = move |manifest| attempts.iter().map(move |settings| (manifest, settings));
    manifests.iter().flat_map(with_all)
}

fn describe_started(jobs: &[Arc<jobs::Job>], submission: &Submission) -> Vec<String> {
    let describe = |job: &Arc<jobs::Job>| match job_settings::describe(&job.manifest.settings) {
        nothing if nothing.is_empty() => format!("job {} has started", job.number),
        settings => format!("job {} has started, with {settings}", job.number),
    };
    let mut lines: Vec<String> = jobs.iter().map(describe).collect();
    if let ([manifest], false) = (&*submission.manifests, submission.tried.is_empty()) {
        let manifest = manifest.display();
        lines.push(format!("\nTo see which is the best, run \"mulo metrics {manifest}\"."));
    }
    lines
}

async fn show_candidates(
    node: &Arc<Node>,
    manifest: &Path,
    units: Option<u32>,
    first: bool,
) -> Result<Vec<String>> {
    let candidates = candidates::for_manifest(node, manifest, units, first).await?;
    let choice = describe_choice(&candidates);
    let show = |machine: &Candidate| format!("{:<20} {}", machine.name, machine.words);
    let notes = candidates.notes.iter().chain([&choice]).map(|note| format!("\n{note}"));
    Ok(candidates.machines.iter().map(show).chain(notes).collect())
}

/// What happens to a job if our owner chooses no machine for it.
fn describe_choice(Candidates { machines, choice, .. }: &Candidates) -> String {
    let chosen = machines.iter().find(|machine| Some(&machine.fingerprint) == choice.as_ref());
    let what_happens = match chosen {
        Some(machine) => format!("Mulo would choose {} now", machine.name),
        None if machines.iter().any(|machine| machine.can_run_it) => {
            "Its units would go to all those that can run it".into()
        }
        None => return "None of them can run it now, so it would wait until one can.".into(),
    };
    format!("{what_happens}. To choose by yourself, add \"--on MACHINE\" to \"mulo submit\".")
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

fn show_jobs(node: &Node, search: &str) -> Vec<String> {
    let mut jobs = node.jobs.list();
    if jobs.is_empty() {
        return vec!["No job was sent yet.".into()];
    }
    jobs.retain(|job| notes::is_found(job, search));
    if jobs.is_empty() {
        return vec![format!("No job has \"{search}\" in its name, settings, note or state.")];
    }
    let below = |text: String| format!("{:26}{text}", "");
    let show = |job: &Arc<jobs::Job>| {
        let (number, name) = (job.number, &job.manifest.job.name);
        let names = |machines: BTreeSet<NodeId>| {
            (!machines.is_empty()).then(|| node.names_of(&machines).join(" and "))
        };
        let machines = node.dispatcher.machines_of(job);
        let now = names(machines).map(|names| format!("now on {names}"));
        let time = job.time_left().map(|time| format!("{time} left"));
        let state = [Some(job.describe()), now, time].into_iter().flatten();
        let title = format!("{number:>3}  {name:<20} {}", state.collect::<Vec<_>>().join(", "));
        let chosen = names(job.only_on()).map(|names| below(format!("only on {names}")));
        let best = job.progress.report().best.clone();
        let best = best.map(|best| below(format!("best: {best}")));
        let settings = job_settings::describe(&job.manifest.settings);
        let settings = (!settings.is_empty()).then(|| below(format!("with {settings}")));
        let note = Some(job.note().in_words()).filter(|note| !note.is_empty());
        let note = note.map(|note| below(format!("note: {note}")));
        let cleaned =
            job.is_cleaned().then(|| below("its results were deleted to free space".into()));
        // A job that has left no results may still have said something.
        let mut places = [job.results.clone(), log::place(&job.results)].into_iter();
        let place = places.find(|place| place.exists());
        let place = place.map(|place| below(place.display().to_string()));
        [Some(title), note, settings, chosen, best, cleaned, place].into_iter().flatten()
    };
    let mut lines: Vec<String> = jobs.iter().flat_map(show).collect();
    lines.extend(leaving::what_to_expect(node).map(|what| format!("\n{what}")));
    if jobs.iter().any(|job| job.has_ended() && !job.is_done()) {
        lines.push(
            "\nTo go on with a job that failed or was cancelled, run \"mulo resume NUMBER\"."
                .into(),
        );
    }
    lines
}

fn annotate(node: &Node, job: u32, changes: &NoteChanges) -> Result<Vec<String>> {
    let job = node.jobs.annotate(job, changes)?;
    let (number, name, note) = (job.number, &job.manifest.job.name, job.note());
    let what = if note.is_empty() { "has no note".into() } else { note.in_words() };
    Ok(vec![format!("Job {number}, {name}: {what}")])
}

/// Deletes the results of these jobs, or shows how much space they take.
async fn clean(node: &Node, chosen: &[u32], is_sure: bool) -> Result<Vec<String>> {
    let mut all = cleaning::find(node).await?;
    if !chosen.is_empty() {
        for number in chosen {
            let (job, jobs) = (node.jobs.find(*number)?, node.jobs.list());
            if let Some(reason) = cleaning::why_they_stay(&job, &jobs, &node.jobs.keepers) {
                bail!("the results of job {number} have to stay: {reason}");
            }
        }
        all.retain(|job| chosen.contains(&job.number));
    }
    if all.is_empty() {
        return Ok(vec!["There is nothing to delete.".into()]);
    }
    let size = Size(all.iter().map(|job| job.bytes).sum()).in_words();
    if is_sure {
        ensure!(!chosen.is_empty(), "say which jobs: \"mulo clean\" shows them");
        for job in &all {
            cleaning::clean(node, job.number).await?;
        }
        return Ok(vec![format!("{size} are free again.")]);
    }
    let show = |job: &cleaning::Cleanable| {
        let more = [&job.state, &job.settings, &job.note];
        let more = more.into_iter().filter(|text| !text.is_empty()).cloned().collect::<Vec<_>>();
        format!("{:>3}  {:<20} {:>8}  {}", job.number, job.name, job.size, more.join(", "))
    };
    let numbers = all.iter().map(|job| job.number.to_string()).collect::<Vec<_>>().join(" ");
    let mut lines: Vec<String> = all.iter().map(show).collect();
    lines.push(format!("\nThe results of these jobs take {size}. Nothing is deleted yet."));
    lines.push(format!(
        "To delete them, run \"mulo clean {numbers} --yes\". This cannot be undone."
    ));
    lines.push("Their metrics, logs and recipes stay, but they cannot be resumed any more.".into());
    lines.push("To keep those of a job, run \"mulo note NUMBER --keep\".".into());
    Ok(lines)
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

async fn show_peers(node: &Arc<Node>) -> Result<Vec<String>> {
    let show = |name: &str, code: &str, state: &str| format!("{name:<20} {code}  {state}");
    let descriptions = statistics::ask_everyone(node).await;
    let describe = |code: &str| {
        let description = descriptions.get(code).into_iter().flatten();
        description.map(|line| format!("    {line}"))
    };
    let own_code = fingerprint(node.id);
    let mut lines = vec![show(&node.name(), &own_code, "this node")];
    lines.extend(describe(&own_code));

    let peers = status::peers(node)?;
    for peer in &peers {
        let problem = peer.state.problem(&own_code);
        let state = match &peer.state {
            PeerState::Connected { until: Some(time) } => {
                format!("trusted, connected, lent until {time}")
            }
            PeerState::Resting => "trusted, connected, not lent at the moment".into(),
            PeerState::Stranger => "not trusted".into(),
            PeerState::Asking => "not trusted, but it trusts this node".into(),
            _ => problem.map_or("trusted, connected".into(), |it| format!("trusted, but {it}")),
        };
        let sending = peer.sending.as_ref().map(|speed| format!("{speed} to it"));
        let receiving = peer.receiving.as_ref().map(|speed| format!("{speed} from it"));
        let wrong = (peer.wrong > 0).then(|| format!("wrong results so far: {}", peer.wrong));
        let waking = peer.can_be_woken.then(|| "a job will wake it if it is asleep".into());
        let all = [Some(state), waking, sending, receiving, wrong].into_iter().flatten();
        let all: Vec<String> = all.collect();
        let names = match &peer.own_name {
            Some(own_name) => format!("{} ({own_name})", peer.name),
            None => peer.name.clone(),
        };
        lines.push(show(&names, &peer.fingerprint, &all.join(", ")));
        lines.extend(describe(&peer.fingerprint));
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

/// Tests the lines, and shows the fastest first.
async fn test_lines(node: &Node, machines: &[String]) -> Result<Vec<String>> {
    let mut chosen = naming::find_workers(node, machines)?;
    if chosen.is_empty() {
        chosen = node.network.connected();
        ensure!(!chosen.is_empty(), "no other machine can be reached: see \"mulo peers\"");
    }
    let show = |line: line::TestedLine| {
        let parts = [
            line.sending.map(|speed| format!("{speed:>8} to it")),
            line.receiving.map(|speed| format!("{speed:>8} from it")),
            line.answers_in.map(|time| format!("answers in {time}")),
            line.trouble,
        ];
        let parts: Vec<String> = parts.into_iter().flatten().collect();
        format!("{:<20} {}", line.name, parts.join("   "))
    };
    Ok(line::test_all(node, chosen).await.into_iter().map(show).collect())
}

fn trust(node: &Node, other: &str, address: Option<SocketAddr>) -> Result<Vec<String>> {
    let neighbours = node.network.neighbours.list();
    let around = neighbours.keys().copied().chain(node.network.asking.list());
    let id = net::find(other, around)?;
    ensure!(id != node.id, "this is the fingerprint of this node itself");
    let name = neighbours.get(&id).map_or_else(|| fingerprint(id), |other| other.name.clone());
    node.ledger.trust(id, &name, address)?;
    node.network.trust_has_changed();
    Ok(vec![format!(
        "{} is trusted. If you have not done it yet, run \"mulo trust {}\" there too.",
        node.name_of(id),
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
        Ok(gpu) if lent.gpu => gpu.to_string(),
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
        format!("  alone      {}", describe_alone(&lent)),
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
    lines.push(format!("  busy       {}", describe_hidden(&lent)));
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

fn describe_alone(lent: &Settings) -> String {
    match lent.alone {
        Alone::Never => "never: a training stops while the machine that sent it is away".into(),
        Alone::For(time) => {
            format!("{time} at most with a training, while the machine that sent it is away")
        }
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

/// What others see about how busy this machine is.
fn describe_hidden(lent: &Settings) -> String {
    if lent.hidden.len() == Detail::value_variants().len() {
        return "others cannot see how busy this machine is".into();
    }
    let hidden: Vec<String> = lent.hidden.iter().map(ToString::to_string).collect();
    let except = if hidden.is_empty() { "" } else { ", except " };
    format!("others see how busy this machine is{except}{}", hidden.join(", "))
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
