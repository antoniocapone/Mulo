//! What each machine could do for a job, for an owner who is about to choose one.
//!
//! The machines are asked as when a job looks for one by itself, and the dispatcher
//! compares them in the same way. So this says what Mulo would do, before it does it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use chrono::Local;
use futures_util::future::join_all;
use serde::Serialize;
use tokio::task::spawn_blocking;

use crate::availability::{Availability, on_the_clock};
use crate::dispatcher::{Before, Place, Rest};
use crate::experience::Experience;
use crate::inputs::{self, Sources};
use crate::job::{Manifest, Needs, UnitFile};
use crate::job_settings::JobSettings;
use crate::jobs::Job;
use crate::net::{NodeId, fingerprint};
use crate::node::Node;
use crate::offers::{self, Offer};
use crate::precedence;
use crate::quantity::TimeSpan;
use crate::requester::Answer;
use crate::status;
use crate::units::Units;

#[derive(Debug, Serialize)]
pub struct Candidates {
    /// All those that our owner can choose. Where the job ends first comes first.
    pub machines: Vec<Candidate>,
    /// The fingerprint of the one that Mulo would choose now. Missing if no machine can
    /// run the job, or if it is split and goes to all of them.
    pub choice: Option<String>,
    /// What else there is to know before choosing.
    pub notes: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct Candidate {
    pub name: String,
    pub fingerprint: String,
    pub can_run_it: bool,
    /// Whether it could begin at once, or as soon as the unit of someone else has ended.
    pub has_time_now: bool,
    /// Such as `after job 11, done in about 3 hours`.
    pub words: String,
}

/// What we ask the machines about: a job that our owner may send, or one that is here.
struct Question {
    /// Of two jobs that go to the same machine, the one with the larger precedence is first.
    /// If it is the same, the one with the lower number.
    number: u32,
    precedence: u32,
    path: PathBuf,
    sources: Sources,
    /// Those that the job has collected, if it has begun.
    files: Option<Vec<UnitFile>>,
    rounds_left: u32,
    /// The machines that are working on it.
    runs_on: BTreeSet<NodeId>,
    /// How long it is still going to work there, if anyone can tell.
    time_left: Option<String>,
}

/// What a machine has to know about the job, and what we know about it.
struct Measures {
    needs: Needs,
    /// How many bytes travel in every round, and how many only once.
    sizes: (u64, u64),
    experience: Experience,
}

/// For a manifest that our owner may send, split into so many units if they say so, and
/// before their other jobs if it comes `first`.
pub async fn for_manifest(
    node: &Arc<Node>,
    path: &Path,
    units: Option<u32>,
    first: bool,
) -> Result<Candidates> {
    let sources = inputs::find(
        &node.jobs.list(),
        Manifest::read_with(path, units, &JobSettings::new())?,
        None,
    )?;
    if first {
        precedence::check(&sources.manifest)?;
    }
    let question = Question {
        number: u32::MAX,
        precedence: if first { precedence::next(&node.jobs) } else { 0 },
        path: path.to_owned(),
        rounds_left: sources.manifest.rounds(),
        sources,
        files: None,
        runs_on: BTreeSet::new(),
        time_left: None,
    };
    question.ask_everyone(node).await
}

/// For a job that our owner may move or, if it has ended, let go on elsewhere.
pub async fn for_job(node: &Arc<Node>, job: &Job) -> Result<Candidates> {
    let sources = if job.has_ended() {
        // All of this is read again when the job goes on.
        let manifest = Manifest::read_with(&job.path, job.units, &job.settings)?;
        inputs::find(&node.jobs.list(), manifest, Some(job.number))?
    } else {
        let is_missing = |other: &&u32| node.jobs.find(**other).is_ok_and(|other| !other.is_done());
        let waits_for = job.waits_for.iter().filter(is_missing).copied().collect();
        Sources { manifest: job.manifest.clone(), waits_for, news: Vec::new() }
    };
    let rounds_over = job.progress.report().rounds_over();
    let question = Question {
        number: job.number,
        precedence: *job.precedence.borrow(),
        path: job.path.clone(),
        files: node.jobs.diary.files_of(job.number)?,
        rounds_left: sources.manifest.rounds().saturating_sub(rounds_over),
        sources,
        runs_on: node.dispatcher.machines_of(job),
        time_left: job.time_left(),
    };
    question.ask_everyone(node).await
}

impl Question {
    async fn ask_everyone(self, node: &Arc<Node>) -> Result<Candidates> {
        let question = Arc::new(self);
        let measure = {
            let (node, question) = (node.clone(), question.clone());
            move || question.measure(&node)
        };
        // There may be thousands of files.
        let measures = spawn_blocking(measure).await??;

        let present = node.workers();
        let (offers, mut others) = hear_from(node, &present, &measures.needs).await;
        others.extend(those_out_of_reach(node, &present)?);

        let rest = question.what_is_left(node, &measures, offers);
        let (number, precedence) = (question.number, question.precedence);
        let (places, choice) =
            node.dispatcher.places_for(number, precedence, rest.clone(), node.id);
        let candidate = |place: &Place| Candidate {
            can_run_it: true,
            has_time_now: question.has_time_now(place, &rest),
            ..Candidate::new(node, place.machine, question.describe(node, place, &rest))
        };
        Ok(Candidates {
            machines: places.iter().map(candidate).chain(others).collect(),
            choice: choice.filter(|_| question.is_whole()).map(fingerprint),
            notes: question.notes(node),
        })
    }

    fn manifest(&self) -> &Manifest {
        &self.sources.manifest
    }

    fn is_whole(&self) -> bool {
        self.manifest().is_whole()
    }

    fn measure(&self, node: &Node) -> Result<Measures> {
        let manifest = self.manifest();
        let experience = Experience::with(&node.jobs, &self.path, manifest.units_per_round())?;
        if !self.sources.waits_for.is_empty() {
            // Some files are not there yet, and nobody knows how large they will be.
            return Ok(Measures { needs: manifest.needs(&[])?, sizes: (0, 0), experience });
        }
        let files = match &self.files {
            Some(files) => files.clone(),
            None => {
                let libraries = node.runner.libraries_at_hand(&manifest.job);
                [manifest.measure_files()?, libraries.unwrap_or_default()].concat()
            }
        };
        let units = Units::new(manifest, &manifest.job.name, 0, files)?;
        Ok(Measures { needs: units.needs().clone(), sizes: units.sizes(), experience })
    }

    /// The same that a job says when it looks for a machine by itself.
    fn what_is_left(
        &self,
        node: &Node,
        measures: &Measures,
        offers: BTreeMap<NodeId, Option<Offer>>,
    ) -> Rest {
        let Measures { needs, sizes: (state, files), experience } = measures;
        let choice = |(machine, offer)| {
            let line = node.network.traffic_with(machine).line();
            // Of a job that is split, our owner sees how long one unit takes.
            let has_files = self.runs_on.contains(&machine) || !self.is_whole();
            let files = if has_files { 0 } else { *files };
            (machine, experience.expect_of(machine, offer, line, *state, files))
        };
        let rounds = if self.is_whole() { self.manifest().rounds() } else { 1 };
        Rest {
            is_asking: false,
            cpus: needs.limits.cpus,
            memory: needs.limits.memory,
            rounds,
            rounds_left: self.rounds_left.min(rounds),
            work: experience.usual_work(node.id),
            choices: offers.into_iter().map(choice).collect(),
        }
    }

    /// Whether a machine has nothing else of ours, or of its owner, to do before the job.
    fn has_time_now(&self, place: &Place, rest: &Rest) -> bool {
        let offer = &rest.choices[&place.machine].offer;
        let has_time_for_us = offer.as_ref().is_none_or(|offer| offer.share > 0.0);
        // The units of a job that is split take turns with those of our other jobs.
        has_time_for_us && (place.after.is_none() || !self.is_whole())
    }

    /// When a machine would do the job, and how long this would take.
    fn describe(&self, node: &Node, place: &Place, rest: &Rest) -> String {
        let machine = place.machine;
        let Some(offer) = &rest.choices[&machine].offer else {
            return "its version of Mulo is too old to say how fast it is".into();
        };
        if offer.share == 0.0 {
            return "busy with the jobs of its owner".into();
        }
        let beside = place.beside.or_else(|| self.split_job_on(node, machine));
        let state = match (place.after, beside) {
            _ if self.runs_on.contains(&machine) => "it is there now".into(),
            (Some(before), _) if self.is_whole() => format!("after {before}"),
            (Some(Before::Job(other) | Before::RoundOf(other)), _) | (None, Some(other)) => {
                format!("shared with job {other}")
            }
            _ if offer.share < 1.0 => "shared with others".into(),
            _ => "free".into(),
        };
        let parts = [Some(state), self.describe_time(node, place, rest), describe_end(node, place)];
        parts.into_iter().flatten().collect::<Vec<_>>().join(", ")
    }

    /// How long a machine needs for the job. If nobody knows this, how fast it is.
    fn describe_time(&self, node: &Node, place: &Place, rest: &Rest) -> Option<String> {
        let about = |seconds: f64| TimeSpan(seconds.round() as u64).roughly();
        if rest.rounds_left == 0 {
            None
        } else if rest.work_on(place.machine).is_none() {
            compare_speeds(node, place.machine, rest)
        } else if !self.is_whole() {
            Some(format!("{} for each unit", about(place.seconds)))
        } else if self.runs_on.contains(&place.machine) {
            self.time_left.as_ref().map(|time| format!("{time} left"))
        } else if place.is_known {
            Some(format!("done in {}", about(place.start + place.seconds)))
        } else {
            Some(format!("then {}", about(place.seconds)))
        }
    }

    /// Another job of ours that is split, and has units there now. The dispatcher does
    /// not know about it, because its units go everywhere.
    fn split_job_on(&self, node: &Node, machine: NodeId) -> Option<u32> {
        let jobs = node.jobs.list();
        let mut others = jobs.iter().filter(|job| job.number != self.number);
        let is_there =
            |job: &&Arc<Job>| !job.manifest.is_whole() && job.runs_on().contains(&machine);
        others.find(is_there).map(|job| job.number)
    }

    fn notes(&self, node: &Node) -> Vec<String> {
        let wait = |other: &u32| {
            format!("It waits for the results of job {other}, and until then this may change.")
        };
        let program = &self.manifest().job;
        let has_libraries = program.libraries.is_empty()
            || self.files.is_some()
            || node.runner.libraries_at_hand(program).is_some();
        let libraries = format!(
            "It needs {}, which this machine gets when you send it. Only then each of the others \
             says whether its owner allows this.",
            program.libraries.join(" and ")
        );
        let is_over = "All its rounds are done. To go on, write a larger number of them in its \
                       manifest.";
        [
            (self.rounds_left == 0).then(|| is_over.into()),
            self.sources.waits_for.first().map(wait),
            (!has_libraries).then_some(libraries),
        ]
        .into_iter()
        .flatten()
        .collect()
    }
}

impl Candidate {
    /// A machine that cannot run the job, unless we know more.
    fn new(node: &Node, machine: NodeId, words: String) -> Candidate {
        let (name, fingerprint) = (node.name_of(machine), fingerprint(machine));
        Candidate { name, fingerprint, can_run_it: false, has_time_now: false, words }
    }
}

/// What each of these machines offers. Those that offer nothing cannot run the job.
async fn hear_from(
    node: &Arc<Node>,
    machines: &BTreeSet<NodeId>,
    needs: &Needs,
) -> (BTreeMap<NodeId, Option<Offer>>, Vec<Candidate>) {
    let ask = async |machine| (machine, offers::ask(node, machine, needs).await);
    let (mut offers, mut others) = (BTreeMap::new(), Vec::new());
    for (machine, answer) in join_all(machines.iter().copied().map(ask)).await {
        let problem = match answer {
            Ok(Answer::Yes(offer)) => {
                offers.insert(machine, offer);
                continue;
            }
            Ok(Answer::No(reason)) => format!("cannot run it: {reason}"),
            Err(error) => format!("{error:#}"),
        };
        others.push(Candidate::new(node, machine, problem));
    }
    (offers, others)
}

/// The machines that we trust and that are not here. A job can still wait for them.
fn those_out_of_reach(node: &Node, present: &BTreeSet<NodeId>) -> Result<Vec<Candidate>> {
    let present: BTreeSet<String> = present.iter().copied().map(fingerprint).collect();
    let us = fingerprint(node.id);
    let candidate = |peer: status::Peer| {
        let problem = peer.state.problem(&us).filter(|_| !present.contains(&peer.fingerprint))?;
        let waking = if peer.can_be_woken { ", but a job wakes it if it is asleep" } else { "" };
        let words = format!("{problem}{waking}");
        let (name, fingerprint) = (peer.name, peer.fingerprint);
        Some(Candidate { name, fingerprint, can_run_it: false, has_time_now: false, words })
    };
    Ok(status::peers(node)?.into_iter().filter_map(candidate).collect())
}

/// Until when a machine is lent, if this is too early for the job.
fn describe_end(node: &Node, place: &Place) -> Option<String> {
    let Availability::Until(end) = node.network.availability_of(place.machine) else {
        return None;
    };
    let seconds = (end - Local::now()).as_seconds_f64();
    let is_too_early = place.is_known && seconds < place.start + place.seconds;
    is_too_early.then(|| format!("but lent only until {}", on_the_clock(end)))
}

/// How fast a machine is for us, compared with our own. If ours cannot run the job, with
/// the slowest of those that can.
fn compare_speeds(node: &Node, machine: NodeId, rest: &Rest) -> Option<String> {
    let speed_for_us = |offer: &Offer| offer.machine.speed * offer.share;
    let offers = rest.choices.iter();
    let speeds =
        offers.filter_map(|(id, choice)| Some((*id, speed_for_us(choice.offer.as_ref()?))));
    let speeds: BTreeMap<NodeId, f64> = speeds.filter(|(_, speed)| *speed > 0.0).collect();
    let slowest = || speeds.iter().min_by(|a, b| a.1.total_cmp(b.1)).map(|(id, _)| *id);
    let other = Some(node.id).filter(|us| speeds.contains_key(us)).or_else(slowest)?;
    let times = speeds[&machine] / speeds[&other];
    let name = if other == node.id { "this machine".into() } else { node.name_of(other) };
    (other != machine).then(|| match times {
        0.95..1.05 => format!("as fast as {name}"),
        10.0.. => format!("{times:.0} times as fast as {name}"),
        _ => format!("{times:.1} times as fast as {name}"),
    })
}
