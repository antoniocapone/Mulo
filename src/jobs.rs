//! The jobs that our owner has sent.
//!
//! They belong to the node, not to whoever sent them. So they go on when a
//! terminal or a page is closed, until they end or their owner cancels them.
//! Not even the end of the node is the end of its jobs: when it starts again,
//! they go on.

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashSet};
use std::iter;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use tokio::sync::{SetOnce, broadcast, watch};
use tokio::task::{JoinError, JoinSet};
use tokio::time::{Instant, timeout};

use crate::cleaning;
use crate::diary::Diary;
use crate::inputs::{self, Sources};
use crate::job::{Manifest, Work};
use crate::job_settings::JobSettings;
use crate::keepers::Keepers;
use crate::log::Log;
use crate::net::NodeId;
use crate::node::Node;
use crate::notes::{Note, NoteChanges};
use crate::progress::{End, Progress, UnitState};
use crate::quantity::{TimeSpan, count};
use crate::recipe;
use crate::saving;
use crate::store::FileHash;
use crate::submit;
use crate::terminal::Terminal;

/// Jobs that have ended are remembered as long as there are no more than these. Those with a
/// note always are.
const MOST_JOBS: usize = 50;
/// Nobody sends the same job more often without ever deleting its results.
const MOST_ATTEMPTS: usize = 1000;
/// How long the jobs of a node that has just started wait for other machines.
const TIME_TO_ARRIVE: Duration = Duration::from_secs(30);

pub struct Jobs {
    /// In the order in which they were sent.
    list: Mutex<Vec<Arc<Job>>>,
    pub diary: Arc<Diary>,
    /// Who goes on with them while we are away.
    pub keepers: Keepers,
    /// The programs that this node has seen running since it has started.
    programs: Mutex<HashSet<FileHash>>,
    /// Passes on every job that ends, to whoever wants to know.
    pub ended: broadcast::Sender<Arc<Job>>,
}

pub struct Job {
    /// What its owner calls it. Names may be the same.
    pub number: u32,
    /// Where its manifest is.
    pub path: PathBuf,
    /// What the manifest said when the job was sent, or resumed.
    pub manifest: Manifest,
    pub results: PathBuf,
    /// The only machines that may work on it. If there are none, all may. Our owner can
    /// choose others at any moment.
    only_on: watch::Sender<BTreeSet<NodeId>>,
    /// How many units our owner wants in each round, if they have said it. The manifest
    /// here already has this number, but the file may have another.
    pub units: Option<u32>,
    /// The settings that our owner has chosen for it, instead of those in the file.
    pub settings: JobSettings,
    /// The jobs whose results it needs. Once they are done it can start.
    pub waits_for: BTreeSet<u32>,
    /// Those with a larger one come first. Our owner can change it at any moment.
    pub precedence: watch::Sender<u32>,
    /// How many rounds were done when our owner last resumed it. From there on it has
    /// all its patience again.
    pub resumed_at: u32,
    pub progress: Progress,
    /// What its scripts print. If the node starts again, this is empty.
    pub terminal: Terminal,
    /// When our owner sent it, or resumed it. Missing if the node has started
    /// since then.
    pub sent_at: Option<Instant>,
    note: Mutex<Note>,
    /// Whether its results were deleted to free space. Then it can never go on.
    pub is_cleaned: AtomicBool,
    /// How it has to end, if it was asked to stop.
    stop: SetOnce<End>,
}

/// What our owner can say about a job when they send it, besides what is in its manifest.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// The only machines that may work on it. If there are none, all may.
    pub only_on: BTreeSet<NodeId>,
    /// How many units they want in each round, if not those of the manifest.
    pub units: Option<u32>,
    /// The settings that are not to be those of the manifest.
    pub settings: JobSettings,
    /// Of the jobs that want the same machine, those with a larger one come first. It is 0
    /// for those that have to wait like any other.
    pub precedence: u32,
}

/// Where the results go, unless our owner says otherwise: to the first of these
/// folders that is free. So every attempt has its own.
fn usual_folders(manifest: &Path, name: &str) -> impl Iterator<Item = PathBuf> {
    // Those of a recipe go next to the ones that it was for.
    let around = recipe::results_around(manifest).map(Path::to_owned);
    let place = around.unwrap_or_else(|| manifest.with_file_name("results"));
    let numbered = (2..).map(move |number: u32| format!("{name}-{number}"));
    iter::once(name.to_owned()).chain(numbered).map(move |folder| place.join(folder))
}

/// The results of the last attempt at a manifest, if some are still there. There may
/// be gaps between the numbers, because our owner can delete what they want.
pub fn last_results(manifest: &Path, name: &str) -> Option<PathBuf> {
    usual_folders(manifest, name).take(MOST_ATTEMPTS).filter(|folder| folder.exists()).last()
}

/// The folder that a job is going to have, if nobody takes it before.
pub fn new_results(manifest: &Path, name: &str) -> PathBuf {
    usual_folders(manifest, name).find(|folder| !folder.exists()).unwrap()
}

/// Starts the job that a manifest describes. From here on it goes on by itself.
pub fn start(
    node: &Arc<Node>,
    path: &Path,
    results: Option<&Path>,
    options: &Options,
) -> Result<Arc<Job>> {
    let manifest = Manifest::read_with(path, options.units, &options.settings)?;
    let is_whole = results.is_none_or(Path::is_absolute);
    ensure!(is_whole, "write the whole path of the folder for the results, from /");
    let sources = inputs::find(&node.jobs.list(), manifest, None)?;
    let folder = match results {
        Some(chosen) => create_chosen_folder(&node.jobs, chosen)?,
        None => create_usual_folder(&node.jobs, path, &sources.manifest.job.name)?,
    };
    let job = node.jobs.add(path, sources, &folder, options);
    let job = job.inspect_err(|_| saving::delete_folder_if_empty(&folder))?;
    if results.is_none() {
        mention_earlier_attempts(&node.jobs, &job);
    }
    set_off(node, &job, submit::run_job(node.clone(), job.clone()));
    Ok(job)
}

/// Creates the folder that our owner has chosen for the results of a new job. If
/// an earlier job has left it there, that may be the one to go on with.
fn create_chosen_folder(jobs: &Jobs, folder: &Path) -> Result<PathBuf> {
    let earlier = jobs.last_with_results_in(folder);
    if let Some(running) = earlier.as_ref().filter(|job| !job.has_ended()) {
        bail!(
            "job {0} is still running and saves its results in {1}: to start from the beginning, \
             run \"mulo cancel {0}\" first",
            running.number,
            folder.display()
        );
    }
    let advice = earlier.map_or_else(String::new, |job| {
        format!(
            ". To go on with job {0} instead, which has its results there, run \"mulo resume {0}\"",
            job.number
        )
    });
    ensure!(
        saving::create_folder(folder)?,
        "{} already exists: delete it, or choose another folder{advice}",
        folder.display()
    );
    Ok(folder.to_owned())
}

/// Creates the first of the usual folders that is free.
fn create_usual_folder(jobs: &Jobs, manifest: &Path, name: &str) -> Result<PathBuf> {
    // Even if someone has deleted the folder of a job that is running, that job
    // is going to create it again.
    let is_in_use =
        |folder: &Path| jobs.last_with_results_in(folder).is_some_and(|job| !job.has_ended());
    for folder in usual_folders(manifest, name) {
        if !is_in_use(&folder) && saving::create_folder(&folder)? {
            return Ok(folder);
        }
    }
    unreachable!("there is always one more number")
}

/// If this is not the first attempt, our owner should know where to look for the
/// results, and may have wanted to go on with the last one.
fn mention_earlier_attempts(jobs: &Jobs, job: &Job) {
    let usual = usual_folders(&job.path, &job.manifest.job.name).next().unwrap();
    if job.results == usual {
        return;
    }
    let (usual, folder) = (usual.display(), job.results.display());
    job.progress.tell(format!("{usual} is already there, so the results go to {folder}"));
    let is_earlier = |other: &Arc<Job>| other.path == job.path && other.number < job.number;
    let earlier = jobs.list().into_iter().rfind(is_earlier);
    if let Some(earlier) = earlier.filter(|earlier| earlier.has_ended() && !earlier.is_done()) {
        job.progress.tell(format!(
            "to go on with job {0} instead of starting again, run \"mulo cancel {1}\" and then \
             \"mulo resume {0}\"",
            earlier.number, job.number
        ));
    }
}

/// Goes on with a job that failed, was cancelled, or can do more rounds. Its
/// manifest, scripts and inputs are read again, because this is the moment to
/// correct them. The machines and the number of units that our owner has chosen stay
/// the same, unless others are given.
pub fn resume(
    node: &Arc<Node>,
    number: u32,
    only_on: Option<BTreeSet<NodeId>>,
    units: Option<u32>,
) -> Result<Arc<Job>> {
    let job = node.jobs.take_up(number, only_on, units)?;
    set_off(node, &job, submit::run_job(node.clone(), job.clone()));
    Ok(job)
}

/// Goes on with the jobs that were interrupted when the node stopped.
pub fn go_on(node: &Arc<Node>) {
    for job in node.jobs.list().iter().filter(|job| !job.has_ended()) {
        set_off(node, job, do_the_rest(node.clone(), job.clone()));
    }
}

/// Does what is left of a job, once the other machines are here. Without waiting
/// for them, a node that has just started would do by itself what a faster
/// machine does better.
async fn do_the_rest(node: Arc<Node>, job: Arc<Job>) -> Result<()> {
    if node.jobs.keepers.of(job.number).is_some() {
        // Some machine has gone on with it, and it waits for that one all the time it takes.
        return submit::run_job(node, job).await;
    }
    let others = node.ledger.trusted_nodes()?;
    let names_of_the_missing = || {
        let connected = node.network.connected();
        let helpers = others.iter().filter(|other| job.may_run_on(other.id));
        let missing = helpers.filter(|other| !connected.contains(&other.id));
        missing.map(|other| other.name()).collect::<Vec<_>>().join(" and ")
    };
    let (names, seconds) = (names_of_the_missing(), TIME_TO_ARRIVE.as_secs());
    if !names.is_empty() {
        job.progress.tell(format!("giving {names} {seconds} seconds to arrive"));
    }
    let mut changes = node.network.changes();
    let all_are_here = changes.wait_for(|()| names_of_the_missing().is_empty());
    // Whoever is late can still join later.
    let _ = timeout(TIME_TO_ARRIVE, all_are_here).await;
    submit::run_job(node.clone(), job).await
}

/// Lets a job go on by itself from here on, and writes down what it says.
fn set_off(
    node: &Arc<Node>,
    job: &Arc<Job>,
    work: impl Future<Output = Result<()>> + Send + 'static,
) {
    let title = format!("job {}, from {}", job.number, job.path.display());
    match Log::open(&job.results, &title) {
        Ok(log) => job.progress.write_down_in(log),
        Err(error) => {
            job.progress.tell(format!("cannot write down what this job says: {error:#}"));
        }
    }
    tokio::spawn(carry_through(node.clone(), job.clone(), work));
}

/// Follows the work of a job until it ends, for whatever reason.
async fn carry_through(
    node: Arc<Node>,
    job: Arc<Job>,
    work: impl Future<Output = Result<()>> + Send + 'static,
) {
    let mut tasks = JoinSet::new();
    tasks.spawn(work);
    let end = tokio::select! {
        Some(result) = tasks.join_next() => end_after(result),
        end = job.stop.wait() => end.clone(),
    };
    tasks.shutdown().await;
    // If something went wrong before we could take what its keeper has done, it still has it.
    let keepers = &node.jobs.keepers;
    let is_kept =
        matches!(end, End::Failed(_)) && keepers.ahead_with(job.number, &node.network).is_some();
    if end != End::Interrupted {
        saving::delete_folder_if_empty(&job.results);
        let last_lines = job.progress.report().lines.clone();
        if let Err(error) = node.jobs.diary.job_has_ended(job.number, &end, &last_lines) {
            job.progress.tell(format!(
                "cannot write down that this job has ended, so it will go on when the node starts \
                 again: {error:#}"
            ));
        }
        if !is_kept && let Err(error) = keepers.dismiss(job.number) {
            job.progress.tell(format!("cannot write down that nobody keeps it: {error:#}"));
        }
    }
    job.progress.end(end);
    // This only fails if nobody wants to know.
    let _ = node.jobs.ended.send(job);
}

/// How a job ends, after what happened to the task that did its work.
fn end_after(work: Result<Result<()>, JoinError>) -> End {
    match work.map_err(anyhow::Error::from).flatten() {
        Ok(()) => End::Done,
        // Nobody else cancels these tasks: the whole program is stopping, and
        // the job must go on when it starts again.
        Err(error) if error.downcast_ref().is_some_and(JoinError::is_cancelled) => End::Interrupted,
        Err(error) => End::Failed(format!("{error:#}")),
    }
}

impl Jobs {
    /// Remembers the jobs that are in the diary.
    pub fn open(path: &Path) -> Result<Jobs> {
        let read = || {
            let diary = Arc::new(Diary::open(path)?);
            let jobs = diary.jobs()?;
            let keepers = Keepers::read(diary.clone(), jobs.iter().map(|job| job.number))?;
            anyhow::Ok((diary, jobs, keepers))
        };
        let (diary, jobs, keepers) = read().with_context(|| {
            format!("cannot read {}: delete it if you can do without your old jobs", path.display())
        })?;
        let list = Mutex::new(jobs.into_iter().map(Arc::new).collect());
        let ended = broadcast::Sender::new(MOST_JOBS);
        Ok(Jobs { list, diary, keepers, programs: Mutex::default(), ended })
    }

    /// Takes note of the program of a job that runs, or is about to be tried. Returns whether
    /// this is the first time.
    pub fn remember_program(&self, program: FileHash) -> bool {
        self.programs.lock().unwrap().insert(program)
    }

    pub fn list(&self) -> Vec<Arc<Job>> {
        self.list.lock().unwrap().clone()
    }

    pub fn find(&self, number: u32) -> Result<Arc<Job>> {
        let list = self.list();
        Ok(list[place_of(number, &list)?].clone())
    }

    /// Whether another job waits for the results of this one.
    pub fn is_awaited(&self, number: u32) -> bool {
        self.list().iter().any(|job| !job.has_ended() && job.waits_for.contains(&number))
    }

    /// Only the last one may still be running, because the others had to end
    /// before it could have their folder.
    fn last_with_results_in(&self, folder: &Path) -> Option<Arc<Job>> {
        self.list().into_iter().rfind(|job| job.results == folder)
    }

    /// Interrupts all jobs, because the node is closing. Returns when nothing of
    /// them is running any more.
    pub async fn stop_everything(&self) {
        let jobs = self.list();
        jobs.iter().for_each(|job| job.stop(End::Interrupted));
        for job in jobs {
            job.progress.wait_for_the_end().await;
        }
    }

    fn add(
        &self,
        path: &Path,
        sources: Sources,
        results: &Path,
        options: &Options,
    ) -> Result<Arc<Job>> {
        let mut list = self.list.lock().unwrap();
        while list.len() >= MOST_JOBS
            && let Some(oldest) =
                list.iter().position(|job| job.has_ended() && job.note().is_empty())
        {
            let number = list.remove(oldest).number;
            self.keepers.dismiss(number)?;
            self.diary.forget(number)?;
        }
        let Sources { manifest, waits_for, news } = sources;
        let number = self.diary.add(path, &manifest, results, &waits_for, options)?;
        list.push(Arc::new(self.diary.job(number)?.sent_now(news)));
        Ok(list.last().unwrap().clone())
    }

    /// From now on, lets only these machines work on a job that has not ended, or all if
    /// there are none. The job tells the `news`.
    pub fn choose_machines(
        &self,
        job: &Job,
        only_on: BTreeSet<NodeId>,
        news: String,
    ) -> Result<()> {
        self.diary.choose_machines(job.number, &only_on)?;
        job.progress.tell(news);
        job.only_on.send_replace(only_on);
        Ok(())
    }

    /// From now on, a job that has not ended comes before all those with less precedence.
    pub fn give_precedence(&self, job: &Job, precedence: u32) -> Result<()> {
        self.diary.give_precedence(job.number, precedence)?;
        job.progress.tell("this job comes before the others from now on".into());
        job.precedence.send_replace(precedence);
        self.keepers.report_new_order();
        Ok(())
    }

    /// Changes what our owner has written about a job.
    pub fn annotate(&self, number: u32, changes: &NoteChanges) -> Result<Arc<Job>> {
        // If it is resumed at this moment, the new job must not have the old note.
        let list = self.list.lock().unwrap();
        let job = &list[place_of(number, &list)?];
        let note = job.note().with(changes)?;
        self.diary.remember_note(number, &note)?;
        job.write_note(note);
        Ok(job.clone())
    }

    /// From now on, nobody uses the results of a job any more, so they can be deleted. Fails
    /// if they have to stay.
    pub fn give_up_results(&self, number: u32) -> Result<Arc<Job>> {
        let list = self.list.lock().unwrap();
        let job = &list[place_of(number, &list)?];
        if let Some(reason) = cleaning::why_they_stay(job, &list, &self.keepers) {
            bail!("the results of job {number} have to stay: {reason}");
        }
        self.diary.job_is_cleaned(number)?;
        job.is_cleaned.store(true, Ordering::Relaxed);
        Ok(job.clone())
    }

    /// Lets a job that has ended go on, with what its manifest says now.
    fn take_up(
        &self,
        number: u32,
        only_on: Option<BTreeSet<NodeId>>,
        units: Option<u32>,
    ) -> Result<Arc<Job>> {
        let mut list = self.list.lock().unwrap();
        let place = place_of(number, &list)?;
        let (job, newer) = (&list[place], &list[place + 1..]);
        ensure!(
            job.has_ended(),
            "job {number} is still running: \"mulo jobs\" shows how it is going"
        );
        ensure!(
            !job.is_cleaned(),
            "job {number} cannot go on, because its results were deleted to free space: to start \
             from the beginning, submit it again"
        );
        if let Some(other) = newer.iter().find(|other| other.results == job.results) {
            bail!(
                "job {number} cannot go on, because {} now has the results of job {}",
                job.results.display(),
                other.number
            );
        }
        let units = units.or(job.units);
        let settings = job.settings.clone();
        let manifest = Manifest::read_with(&job.path, units, &settings)?;
        job.check_that_it_fits(&manifest, self.diary.units_done(number)?.len() as u32)?;
        let Sources { manifest, waits_for, news } = inputs::find(&list, manifest, Some(number))?;
        let only_on = only_on.unwrap_or_else(|| job.only_on());
        // Whatever it came before when it was sent may have ended long ago.
        let options = Options { only_on, units, settings, precedence: 0 };
        // Its scripts go on below what they have printed before.
        let terminal = job.terminal.clone();
        self.diary.start_again(number, &manifest, &waits_for, &options)?;
        list[place] = Arc::new(Job { terminal, ..self.diary.job(number)?.sent_now(news) });
        Ok(list[place].clone())
    }
}

/// Whether a machine is one of those that our owner has chosen. Without a choice, all are.
pub fn includes(chosen: &BTreeSet<NodeId>, machine: NodeId) -> bool {
    chosen.is_empty() || chosen.contains(&machine)
}

fn place_of(number: u32, list: &[Arc<Job>]) -> Result<usize> {
    let place = list.iter().position(|job| job.number == number);
    place.with_context(|| format!("there is no job {number}: \"mulo jobs\" lists them"))
}

impl Job {
    pub fn new(
        number: u32,
        path: PathBuf,
        manifest: Manifest,
        results: PathBuf,
        options: Options,
    ) -> Job {
        Job {
            number,
            path,
            manifest,
            results,
            only_on: watch::Sender::new(options.only_on),
            units: options.units,
            settings: options.settings,
            waits_for: BTreeSet::new(),
            precedence: watch::Sender::new(options.precedence),
            resumed_at: 0,
            progress: Progress::default(),
            terminal: Terminal::default(),
            sent_at: None,
            note: Mutex::default(),
            is_cleaned: AtomicBool::new(false),
            stop: SetOnce::new(),
        }
    }

    /// The same job, which our owner has just sent or resumed, and what there is to
    /// say about it.
    fn sent_now(self, news: Vec<String>) -> Job {
        news.into_iter().for_each(|line| self.progress.tell(line));
        Job { sent_at: Some(Instant::now()), ..self }
    }

    /// What our owner has written about it.
    pub fn note(&self) -> Note {
        self.note.lock().unwrap().clone()
    }

    /// Without telling the diary.
    pub fn write_note(&self, note: Note) {
        *self.note.lock().unwrap() = note;
    }

    pub fn is_cleaned(&self) -> bool {
        self.is_cleaned.load(Ordering::Relaxed)
    }

    /// The machines that our owner has chosen for the job, if any.
    pub fn only_on(&self) -> BTreeSet<NodeId> {
        self.only_on.borrow().clone()
    }

    /// Whether our owner lets this machine work on the job.
    pub fn may_run_on(&self, worker: NodeId) -> bool {
        includes(&self.only_on.borrow(), worker)
    }

    /// Whether this job comes before another one, if both want the same machine.
    pub fn comes_before(&self, other: &Job) -> bool {
        self.order() < other.order()
    }

    /// The first job is the one with the least.
    pub fn order(&self) -> (Reverse<u32>, u32) {
        (Reverse(*self.precedence.borrow()), self.number)
    }

    /// Reports every new choice of our owner.
    pub fn choices(&self) -> watch::Receiver<BTreeSet<NodeId>> {
        self.only_on.subscribe()
    }

    /// Returns as soon as this machine may not work on the job any more.
    pub async fn wait_until_left_out(&self, worker: NodeId) {
        // This cannot fail, because `self` can still change it.
        let _ = self.choices().wait_for(|chosen| !includes(chosen, worker)).await;
    }

    /// If the job goes on after a stop, says how much of it was done before.
    pub fn tell_what_is_done(&self, done: u32, all: u32, thing: &str) {
        if done > 0 {
            self.progress.tell(format!("going on: {done} of {} done", count(all, thing)));
        }
    }

    /// Stops the job soon. What it has saved so far stays.
    pub fn cancel(&self) {
        self.stop(End::Cancelled);
    }

    fn stop(&self, end: End) {
        // Whoever was first decides how it ends.
        let _ = self.stop.set(end);
    }

    /// Fails if what is done would be of no use with this manifest, or if there
    /// is nothing left to do.
    fn check_that_it_fits(&self, manifest: &Manifest, rounds_done: u32) -> Result<()> {
        let path = self.path.display();
        match (&self.manifest.work, &manifest.work) {
            (Work::Map { units: before, .. }, Work::Map { units: now, .. }) => ensure!(
                before == now,
                "{path} now splits the job into {} instead of {before}, so what is done would be \
                 of no use: submit it as a new job",
                count(*now, "unit")
            ),
            (Work::Rounds { .. }, Work::Rounds { rounds, .. }) => ensure!(
                rounds_done < *rounds,
                "nothing is left to do after {}: for more, write a larger number of \"rounds\" in \
                 {path}",
                count(rounds_done, "round")
            ),
            _ => bail!("{path} now describes a job of another kind: submit it as a new job"),
        }
        Ok(())
    }

    pub fn has_ended(&self) -> bool {
        self.progress.report().end.is_some()
    }

    pub fn is_done(&self) -> bool {
        self.progress.report().end == Some(End::Done)
    }

    /// Whether it is done although some of its rounds are not, because it was not
    /// getting better any more.
    pub fn ended_early(&self) -> bool {
        self.is_done() && self.progress.report().rounds_over() < self.manifest.rounds()
    }

    /// How long it is still going to work, such as `about 5 minutes`, if anyone can
    /// tell.
    pub fn time_left(&self) -> Option<String> {
        let report = self.progress.report();
        let end = report.expected_end.filter(|_| report.end.is_none())?;
        let seconds = end.checked_duration_since(Instant::now())?.as_secs();
        (seconds > 0).then(|| TimeSpan(seconds).roughly())
    }

    /// The machines that are working on it now.
    pub fn runs_on(&self) -> BTreeSet<NodeId> {
        let report = self.progress.report();
        let running = report.rounds.iter().flatten().filter_map(|unit| match unit {
            UnitState::RunningOn(worker) => Some(*worker),
            _ => None,
        });
        running.collect()
    }

    /// How it is going, in a few words.
    pub fn describe(&self) -> String {
        let report = self.progress.report();
        if let (None, Some(what)) = (&report.end, &report.waiting_for) {
            return format!("waiting for {what}");
        }
        let is_done = |unit: &UnitState| matches!(unit, UnitState::DoneBy(_));
        let rounds_over = report.rounds_over();
        match (&report.end, &self.manifest.work) {
            (Some(End::Done), Work::Rounds { rounds, .. }) if rounds_over < *rounds => {
                format!("done after {rounds_over} of {}", count(*rounds, "round"))
            }
            (Some(end), _) => end.to_string(),
            (None, Work::Map { units, .. }) => {
                let done = report.rounds.iter().flatten().filter(|unit| is_done(unit)).count();
                format!("{done} of {} done", count(*units, "unit"))
            }
            (None, Work::Rounds { rounds, .. }) => {
                format!("{rounds_over} of {} done", count(*rounds, "round"))
            }
        }
    }
}

#[cfg(test)]
pub mod tests {
    use std::fs;

    use anyhow::anyhow;
    use tokio::time::advance;

    use super::*;
    use crate::job::UnitFile;

    pub const INDEPENDENT: &str = "kind = \"map\"\nunits = 4";
    pub const TRAINING: &str =
        "kind = \"rounds\"\nrounds = 3\nunits = 2\nstate = \"state.safetensors\"";

    /// The manifest of a job that is split into units in this way.
    pub fn manifest(work: &str) -> Manifest {
        let program = "name = \"job\"\nimage = \"torch\"\ncode = \"code\"\nrun = [\"python\"]";
        let text = format!("[job]\n{program}\n[work]\n{work}\n[limits]\ntimeout = \"7m\"");
        toml::from_str(&text).unwrap()
    }

    pub fn no_jobs() -> Jobs {
        Jobs::open(Path::new(":memory:")).unwrap()
    }

    /// Adds one more job from the same place, which is split into units in this way.
    pub fn add_to(jobs: &Jobs, work: &str) -> Arc<Job> {
        let (path, results) = (Path::new("/job.toml"), Path::new("/results"));
        jobs.add(path, alone(manifest(work)), results, &Options::default()).unwrap()
    }

    /// What becomes of a job that needs nothing from others.
    fn alone(manifest: Manifest) -> Sources {
        inputs::find(&[], manifest, None).unwrap()
    }

    #[test]
    fn old_jobs_are_forgotten_but_never_one_that_is_still_running_or_has_a_note() {
        let jobs = no_jobs();
        let running = add_to(&jobs, TRAINING);
        let noted = add_to(&jobs, TRAINING);
        noted.progress.end(End::Done);
        let text = Some("a note".into());
        jobs.annotate(noted.number, &NoteChanges { text, ..NoteChanges::default() }).unwrap();
        (0..2 * MOST_JOBS).for_each(|_| add_to(&jobs, TRAINING).progress.end(End::Done));
        assert_eq!(jobs.list().len(), MOST_JOBS);
        assert_eq!(jobs.diary.jobs().unwrap().len(), MOST_JOBS);
        assert!(jobs.find(running.number).is_ok() && jobs.find(noted.number).is_ok());
        assert!(jobs.find(noted.number + 1).is_err());
        assert_eq!(add_to(&jobs, TRAINING).number as usize, 2 * MOST_JOBS + 3);
    }

    #[test]
    fn whoever_has_a_damaged_diary_hears_what_to_do() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("jobs.sqlite");
        fs::write(&path, "not a diary".repeat(100)).unwrap();
        let error = Jobs::open(&path).err().unwrap().to_string();
        assert!(error.contains("jobs.sqlite: delete it if you can"), "{error}");
    }

    #[test]
    fn a_job_goes_on_only_if_what_is_done_is_still_of_use() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("job.toml");
        let program = "name = \"job\"\nimage = \"torch\"\ncode = \"code\"\nrun = [\"python\"]";
        let jobs = no_jobs();
        let resume = |before: &str, now: &str| {
            let results = Path::new("/results");
            let sources = alone(manifest(before));
            let job = jobs.add(&path, sources, results, &Options::default()).unwrap();
            let state = UnitFile { path: "state".into(), hash: "0".repeat(64).parse()?, size: 1 };
            for round in 0..3 {
                let units = [(crate::round::tests::someone(1), 1.0); 2];
                jobs.diary.round_is_over(job.number, round, &units, &state)?;
            }
            job.progress.end(End::Failed("no luck".into()));
            std::fs::write(&path, format!("[job]\n{program}\n[work]\n{now}"))?;
            jobs.take_up(job.number, None, None)
        };

        let more_rounds = TRAINING.replace("rounds = 3", "rounds = 5");
        assert_eq!(resume(TRAINING, &more_rounds).unwrap().describe(), "3 of 5 rounds done");
        let one_unit = more_rounds.replace("units = 2", "units = 1");
        assert_eq!(resume(TRAINING, &one_unit).unwrap().describe(), "3 of 5 rounds done");
        for (before, now, reason) in [
            (TRAINING, TRAINING, "nothing is left to do after 3 rounds"),
            (TRAINING, INDEPENDENT, "a job of another kind"),
            (INDEPENDENT, "kind = \"map\"\nunits = 1", "into 1 unit instead of 4"),
            (INDEPENDENT, "kind = \"map\"\nunits = nonsense", "there is a mistake"),
        ] {
            let error = resume(before, now).err().unwrap();
            assert!(format!("{error:#}").contains(reason), "{error:#}");
        }
    }

    #[tokio::test]
    async fn a_job_has_not_failed_only_because_the_program_is_stopping() {
        let task = tokio::spawn(std::future::pending::<()>());
        task.abort();
        let cancelled = task.await.unwrap_err();
        assert_eq!(end_after(Ok(Err(cancelled.into()))), End::Interrupted);
        assert_eq!(end_after(Ok(Err(anyhow!("no luck")))), End::Failed("no luck".into()));
        assert_eq!(end_after(Ok(Ok(()))), End::Done);
    }

    #[test]
    fn the_folder_proposed_for_the_results_is_always_new() {
        let folder = tempfile::tempdir().unwrap();
        let manifest = folder.path().join("job.toml");
        for expected in ["job", "job-2", "job-3"] {
            let results = new_results(&manifest, "job");
            assert_eq!(results, folder.path().join("results").join(expected));
            std::fs::create_dir_all(results).unwrap();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn nobody_says_how_long_a_job_takes_as_if_they_knew() {
        let job = add_to(&no_jobs(), TRAINING);
        assert_eq!(job.time_left(), None);
        let said_with = |seconds| {
            job.progress.show_expected_end(Some(Instant::now() + Duration::from_secs(seconds)));
            job.time_left()
        };
        for (seconds, expected) in [
            (3, "about 10 seconds"),
            (81, "about 90 seconds"),
            (115, "about 2 minutes"),
            (400, "about 7 minutes"),
            (9000, "about 3 hours"),
        ] {
            assert_eq!(said_with(seconds).as_deref(), Some(expected));
        }
        assert_eq!(said_with(0), None, "it may end at any moment");
        advance(Duration::from_secs(60)).await;
        assert_eq!(job.time_left(), None, "it takes longer than we thought");
        said_with(60).unwrap();
        job.progress.end(End::Cancelled);
        assert_eq!(job.time_left(), None);
    }

    #[test]
    fn a_round_counts_once_all_its_units_are_done() {
        let job = add_to(&no_jobs(), TRAINING);
        let node = crate::round::tests::someone(1);
        let (done, running) = (UnitState::DoneBy(node), UnitState::RunningOn(node));
        assert_eq!(job.describe(), "0 of 3 rounds done");
        job.progress.show_units(0, vec![done, done]);
        job.progress.show_units(1, vec![done, running]);
        assert_eq!(job.describe(), "1 of 3 rounds done");
        job.progress.end(End::Failed("no luck".into()));
        assert_eq!(job.describe(), "failed: no luck");
    }
}
