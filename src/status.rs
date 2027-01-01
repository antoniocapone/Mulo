//! What there is to know about a node at one moment. The terminal and the page
//! show the same things, each in its own way.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use chrono::{DateTime, Local};
use serde::Serialize;

use crate::availability::{Availability, on_the_clock};
use crate::job_settings;
use crate::jobs::Job;
use crate::leaving;
use crate::ledger::TrustedNode;
use crate::libraries::LibraryName;
use crate::load::Detail;
use crate::log;
use crate::machine::Device;
use crate::merit;
use crate::metrics;
use crate::net::speed::Meter;
use crate::net::{NodeId, Problem, fingerprint};
use crate::node::Node;
use crate::notes::{self, Note};
use crate::precedence;
use crate::progress::{End, UnitState};
use crate::quantity::{Alone, Hours, Size, TimeSpan};
use crate::queue::UnitOfOthers;

/// Everything that the page shows.
#[derive(Serialize)]
pub struct Status {
    pub name: String,
    pub fingerprint: String,
    pub key: NodeId,
    pub port: u16,
    pub lending: Lending,
    pub wishes: Vec<Wish>,
    pub guests: Vec<Guest>,
    pub peers: Vec<Peer>,
    pub jobs: Vec<JobStatus>,
    /// What becomes of them if this machine is switched off, if any would go on.
    pub leaving: Option<String>,
    /// The command that runs when a job ends. The page cannot change it.
    pub notify: Option<String>,
}

/// What this machine has, and how much of it others may use.
#[derive(Serialize)]
pub struct Lending {
    pub hours: Hours,
    /// Whether others may use it at this moment.
    pub is_open: bool,
    /// Our owner takes it back at this time, such as `23:30`.
    pub stops_at: Option<String>,
    /// Our owner has taken it back, and has not lent it again.
    pub is_taken_back: bool,
    pub has_battery: bool,
    /// Whether others may use it even while it runs on its battery.
    pub lends_on_battery: bool,
    /// It was unplugged a moment ago, and others have to stop at this time.
    pub stops_on_battery_at: Option<String>,
    /// It was unplugged, and nobody else may use it until it is plugged in.
    pub is_unplugged: bool,
    pub cpus: u32,
    pub all_cpus: u32,
    pub gigabytes: f64,
    pub all_gigabytes: f64,
    pub lends_gpu: bool,
    pub gpu: Option<String>,
    /// Why there is no GPU to lend, if so.
    pub no_gpu: Option<String>,
    /// Whether it has a network cable, through which others could wake it.
    pub has_cable: bool,
    /// Whether they may.
    pub wakes: bool,
    pub longest_unit: TimeSpan,
    /// For how long it goes on with a training while the machine that sent it is away.
    pub alone: Alone,
    pub cache: Size,
    /// Those that the jobs of others may bring.
    pub libraries: BTreeSet<LibraryName>,
    /// What others cannot know about how busy it is.
    pub hidden: BTreeSet<Detail>,
}

/// The libraries that someone would like to bring here, and may not.
#[derive(Serialize)]
pub struct Wish {
    pub name: String,
    pub libraries: Vec<LibraryName>,
}

/// Someone who is using this machine.
#[derive(Serialize)]
pub struct Guest {
    pub name: String,
    pub unit: String,
    pub cpus: u32,
    pub gpu: bool,
}

/// Another node.
#[derive(Serialize)]
pub struct Peer {
    /// What our owner calls it.
    pub name: String,
    /// What it calls itself, if our owner has given it a nickname.
    pub own_name: Option<String>,
    pub fingerprint: String,
    pub is_trusted: bool,
    pub state: PeerState,
    /// Whether it may be asleep, and its owner lets us wake it.
    pub can_be_woken: bool,
    /// How fast files travel to it and from it, such as `11 MB/s`: now, or the
    /// last time that they did.
    pub sending: Option<String>,
    pub receiving: Option<String>,
    /// How many of its results were wrong.
    pub wrong: u32,
    /// Credits for what it did for us, and for what we did for it.
    pub received: f64,
    pub given: f64,
    /// How much of what we did for it the other node has accepted.
    pub signed: f64,
    /// What the others that we trust owe it.
    pub owed_by_friends: f64,
    /// Why we do not believe its receipts, if so.
    pub doubt: Option<String>,
    /// Its part of this machine, if everyone we trust wanted it now.
    pub share: f64,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(tag = "is", rename_all = "lowercase")]
pub enum PeerState {
    /// We can use it, but only until this time if there is one, such as `23:30`.
    Connected { until: Option<String> },
    /// It is connected too, but its owner is not lending it at the moment.
    Resting,
    /// We trust it, but it does not trust us yet.
    Waiting,
    /// We trust it, but its version of Mulo does not understand ours.
    Incompatible,
    /// We trust it, but we cannot reach it.
    Unreachable { why: String },
    /// We trust it, but it is not around.
    Away,
    /// It is around, but we do not trust it.
    Stranger,
    /// It trusts us, and waits for us to trust it too.
    Asking,
}

impl PeerState {
    pub fn is_out_of_reach(&self) -> bool {
        matches!(self, PeerState::Away | PeerState::Unreachable { .. })
    }

    /// Why we cannot use a machine that we trust, if so. `us` is our fingerprint.
    pub fn problem(&self, us: &str) -> Option<String> {
        match self {
            PeerState::Waiting => {
                Some(format!("it does not trust this node yet: run \"mulo trust {us}\" there"))
            }
            PeerState::Incompatible => {
                Some("it has another version of Mulo: update both machines".into())
            }
            PeerState::Unreachable { why } => Some(why.clone()),
            PeerState::Away => Some("not around".into()),
            _ => None,
        }
    }
}

/// One of our own jobs.
#[derive(Serialize)]
pub struct JobStatus {
    pub number: u32,
    pub name: String,
    /// Such as `learning_rate 0.01`, or nothing if it has none.
    pub settings: String,
    /// How it is going, in a few words.
    pub state: String,
    /// The names of the machines that are working on it now.
    pub runs_on: Vec<String>,
    /// How long it is still going to work, such as `about 5 minutes`, if anyone can
    /// tell.
    pub time_left: Option<String>,
    pub is_running: bool,
    pub is_done: bool,
    /// Whether it did not do all its rounds, because it was not getting better any more.
    pub ended_early: bool,
    pub has_failed: bool,
    /// How many rounds it has, or none if its units are independent.
    pub rounds: Option<u32>,
    pub units_per_round: u32,
    /// The only machines that may work on it. If there are none, all may.
    pub only_on: Vec<KnownMachine>,
    /// Whether it has to wait for others now, and our owner could put it before them.
    pub could_come_first: bool,
    /// Who got each unit of the rounds that have started.
    pub units: Vec<Vec<Option<Assignment>>>,
    /// The best round so far, in words, if the job looks for it.
    pub best: Option<String>,
    /// What its scripts print. If several run at the same time, each has its own.
    pub screens: Vec<ScreenStatus>,
    pub last_line: Option<String>,
    /// The last things it said, if they were asked for.
    pub lines: Vec<String>,
    /// Where all that it said is, unless there is no such file.
    pub log: Option<PathBuf>,
    /// Whether its units have left numbers that say how good they are.
    pub has_metrics: bool,
    pub manifest: PathBuf,
    /// Missing if there is nothing there yet.
    pub results: Option<PathBuf>,
    pub note: Note,
    /// Whether it is one of those that our owner is looking for.
    pub is_found: bool,
    /// Whether its results were deleted to free space.
    pub is_cleaned: bool,
}

/// What our owner calls a machine, and what tells it from all others.
#[derive(Serialize)]
pub struct KnownMachine {
    pub name: String,
    pub fingerprint: String,
}

/// Who writes on a screen of a job, or was the last that did.
#[derive(Serialize)]
pub struct ScreenStatus {
    /// They are counted from 1.
    pub number: usize,
    pub unit: u32,
    pub worker: KnownMachine,
    pub is_running: bool,
}

#[derive(Serialize)]
pub struct Assignment {
    pub worker: String,
    pub is_done: bool,
}

/// Collects everything. What a job said may be long, so only one of them is
/// quoted in full. The jobs say whether they are among those with these words.
pub fn status(node: &Node, lines_of: Option<u32>, search: &str) -> Result<Status> {
    let jobs = node.jobs.list();
    let show = |job: &Arc<Job>| job_status(node, &jobs, job, lines_of, search);
    Ok(Status {
        name: node.name(),
        fingerprint: fingerprint(node.id),
        key: node.id,
        port: node.network.port(),
        lending: lending(node),
        wishes: wishes(node)?,
        guests: guests(node),
        peers: peers(node)?,
        // The latest comes first.
        jobs: jobs.iter().rev().map(show).collect(),
        leaving: leaving::what_to_expect(node),
        notify: node.queue.lent().notify.map(|chosen| chosen.command),
    })
}

fn lending(node: &Node) -> Lending {
    let (lent, machine) = (node.queue.lent(), &node.machine);
    let gigabytes = |size: Size| size.0 as f64 / Size::gigabytes(1).0 as f64;
    let is_over = |time: &DateTime<Local>| *time <= Local::now();
    let end_on_battery = node.queue.end_on_battery(&lent);
    Lending {
        hours: lent.hours,
        is_open: node.queue.availability() != Availability::NotNow,
        stops_at: lent.stop_at.filter(|time| !is_over(time)).map(on_the_clock),
        is_taken_back: lent.stop_at.as_ref().is_some_and(is_over),
        has_battery: machine.has_battery,
        lends_on_battery: lent.on_battery,
        stops_on_battery_at: end_on_battery.filter(|time| !is_over(time)).map(on_the_clock),
        is_unplugged: end_on_battery.as_ref().is_some_and(is_over),
        cpus: lent.cpus,
        all_cpus: machine.cpus,
        gigabytes: gigabytes(lent.memory),
        all_gigabytes: gigabytes(machine.memory),
        lends_gpu: lent.gpu,
        gpu: machine.gpu.as_ref().ok().map(ToString::to_string),
        no_gpu: machine.gpu.as_ref().err().map(|reason| format!("{reason:#}")),
        has_cable: !node.network.wired_cards().is_empty(),
        wakes: lent.wake,
        longest_unit: lent.longest_unit,
        alone: lent.alone,
        cache: lent.cache,
        libraries: lent.libraries,
        hidden: lent.hidden,
    }
}

/// Only those of nodes that we still trust, because the others cannot use this
/// machine at all.
pub fn wishes(node: &Node) -> Result<Vec<Wish>> {
    let mut libraries: BTreeMap<NodeId, Vec<LibraryName>> = BTreeMap::new();
    for (other, library) in node.queue.wishes() {
        libraries.entry(other).or_default().push(library);
    }
    let trusted = node.ledger.trusted_nodes()?.into_iter();
    let wish = |other: TrustedNode| {
        let libraries = libraries.remove(&other.id)?;
        Some(Wish { name: other.name().to_owned(), libraries })
    };
    Ok(trusted.filter_map(wish).collect())
}

fn guests(node: &Node) -> Vec<Guest> {
    let units = node.queue.units_of_others().into_iter();
    let show = |unit: UnitOfOthers| Guest {
        name: node.name_of(unit.requester),
        unit: unit.name,
        cpus: unit.cpus,
        gpu: unit.device == Device::Cuda,
    };
    units.map(show).collect()
}

/// The nodes that we trust, and then the others around us.
pub fn peers(node: &Node) -> Result<Vec<Peer>> {
    let trusted = node.ledger.trusted_nodes()?;
    let strangers = strangers(node, &trusted);
    let mut peers = trusted_peers(node, trusted)?;
    peers.extend(strangers);
    Ok(peers)
}

fn trusted_peers(node: &Node, trusted: Vec<TrustedNode>) -> Result<Vec<Peer>> {
    let debts = node.ledger.debts()?;
    let all = trusted.iter().map(|other| other.id).collect();
    let shares = merit::shares(&debts.split_among(&all));
    let connected = node.network.connected();
    let neighbours = node.network.neighbours.list();
    let describe = |other: TrustedNode| {
        let may_be_reached = neighbours.contains_key(&other.id) || other.address.is_some();
        let state = match node.network.problem_with(other.id) {
            _ if connected.contains(&other.id) => state_of_connected(node, other.id),
            Some(Problem::NotTrusted) if may_be_reached => PeerState::Waiting,
            Some(Problem::Incompatible) if may_be_reached => PeerState::Incompatible,
            Some(Problem::Other(why)) if may_be_reached => PeerState::Unreachable { why },
            _ => PeerState::Away,
        };
        let history = node.ledger.history(other.id)?;
        let traffic = node.network.traffic_with(other.id);
        let speed = |meter: &Meter| meter.speed().filter(|_| connected.contains(&other.id));
        Ok(Peer {
            name: other.name().to_owned(),
            own_name: other.nickname.is_some().then(|| other.own_name.clone()),
            fingerprint: fingerprint(other.id),
            is_trusted: true,
            can_be_woken: other.waking.is_some() && state.is_out_of_reach(),
            state,
            sending: speed(&traffic.sending),
            receiving: speed(&traffic.receiving),
            wrong: history.wrong,
            received: history.received,
            given: history.given,
            signed: node.ledger.signed_for_by(other.id)?,
            owed_by_friends: debts.of_friends_to(other.id),
            doubt: node.ledger.doubt_about(other.id)?,
            share: shares[&other.id],
        })
    };
    trusted.into_iter().map(describe).collect()
}

fn state_of_connected(node: &Node, other: NodeId) -> PeerState {
    match node.network.availability_of(other) {
        Availability::Always => PeerState::Connected { until: None },
        Availability::Until(end) => PeerState::Connected { until: Some(on_the_clock(end)) },
        Availability::NotNow => PeerState::Resting,
    }
}

fn strangers(node: &Node, trusted: &[TrustedNode]) -> Vec<Peer> {
    let asking = node.network.asking.list();
    // Whoever asks without announcing itself has no name.
    let mut names: BTreeMap<_, _> = asking.iter().map(|id| (*id, fingerprint(*id))).collect();
    let neighbours = node.network.neighbours.list().into_iter();
    names.extend(neighbours.map(|(id, neighbour)| (id, neighbour.name)));
    names.retain(|id, _| trusted.iter().all(|other| other.id != *id));

    let describe = |(id, name)| Peer {
        name,
        own_name: None,
        fingerprint: fingerprint(id),
        is_trusted: false,
        state: if asking.contains(&id) { PeerState::Asking } else { PeerState::Stranger },
        can_be_woken: false,
        sending: None,
        receiving: None,
        wrong: 0,
        received: 0.0,
        given: 0.0,
        signed: 0.0,
        owed_by_friends: 0.0,
        doubt: None,
        share: 0.0,
    };
    names.into_iter().map(describe).collect()
}

fn job_status(
    node: &Node,
    jobs: &[Arc<Job>],
    job: &Job,
    lines_of: Option<u32>,
    search: &str,
) -> JobStatus {
    let state = job.describe();
    let known = |id: NodeId| KnownMachine { name: node.name_of(id), fingerprint: fingerprint(id) };
    let screens = job.terminal.tabs().into_iter().zip(1..).map(|(tab, number)| ScreenStatus {
        number,
        unit: tab.unit,
        worker: known(tab.worker),
        is_running: tab.is_running,
    });
    let wants_lines = lines_of == Some(job.number);
    // The job waits while we look at its report, so take what we need and go.
    let (units, best, end, last_line, lines) = {
        let report = job.progress.report();
        let lines = report.lines.iter().filter(|_| wants_lines).cloned().collect();
        let (units, last_line) = (report.rounds.clone(), report.lines.iter().next_back().cloned());
        (units, report.best.clone(), report.end.clone(), last_line, lines)
    };
    JobStatus {
        number: job.number,
        name: job.manifest.job.name.clone(),
        settings: job_settings::describe(&job.manifest.settings),
        state,
        runs_on: node.names_of(&node.dispatcher.machines_of(job)),
        time_left: job.time_left(),
        is_running: end.is_none(),
        is_done: end == Some(End::Done),
        ended_early: job.ended_early(),
        has_failed: matches!(end, Some(End::Failed(_))),
        rounds: job.manifest.has_rounds().then(|| job.manifest.rounds()),
        units_per_round: job.manifest.units_per_round(),
        only_on: job.only_on().into_iter().map(known).collect(),
        could_come_first: precedence::could_come_first(jobs, job),
        units: assignments(node, &units),
        best: best.map(|best| best.to_string()),
        screens: screens.collect(),
        last_line,
        lines,
        log: Some(log::place(&job.results)).filter(|file| file.exists()),
        has_metrics: metrics::are_there(job),
        manifest: job.path.clone(),
        results: Some(job.results.clone()).filter(|folder| folder.exists()),
        note: job.note(),
        is_found: notes::is_found(job, search),
        is_cleaned: job.is_cleaned(),
    }
}

fn assignments(node: &Node, rounds: &[Vec<UnitState>]) -> Vec<Vec<Option<Assignment>>> {
    let worker = |unit: &UnitState| match unit {
        UnitState::ToDo => None,
        UnitState::RunningOn(worker) => Some((*worker, false)),
        UnitState::DoneBy(worker) => Some((*worker, true)),
    };
    // There may be thousands of units, but the workers are few.
    let workers: BTreeSet<NodeId> =
        rounds.iter().flatten().filter_map(worker).map(|(worker, _)| worker).collect();
    let names: BTreeMap<NodeId, String> =
        workers.into_iter().map(|worker| (worker, node.name_of(worker))).collect();
    let assignment = |unit: &UnitState| {
        let (worker, is_done) = worker(unit)?;
        Some(Assignment { worker: names[&worker].clone(), is_done })
    };
    rounds.iter().map(|round| round.iter().map(assignment).collect()).collect()
}
