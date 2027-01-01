//! Jobs that wait for others, and can be left with the machine that does those.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use mulo::commands::Request;
use mulo::jobs;
use mulo::runner::fake::{Behaviour, STATE};

use crate::errands::{TRAINING, are_the_same, laptop_and_pc, let_it_work_alone, move_to};
use crate::simulation::{
    Job, Machine, SimulatedNode, done_so_far, edit, has_said, introduce, wait_to_hear, wait_until,
};

/// The files that the units of the last job share.
const PICTURES: u32 = 6;

/// A job that draws the data, one that trains on them, and one that tries the network.
struct Chain {
    data: PathBuf,
    train: PathBuf,
    test: PathBuf,
}

fn write(place: &Path, name: &str, run: &str, inputs: &str, work: &str) -> PathBuf {
    let program = format!("name = \"{name}\"\nimage = \"fake\"\ncode = \"code\"\nrun = [{run}]");
    let limits = "cpus = 4\nresults = \"1MB\"";
    let text = format!(
        "[job]\n{program}\n[inputs]\n{inputs}\n[limits]\n{limits}\n[work]\n{work}\n[verify]\n"
    );
    let manifest = place.with_file_name(format!("{name}.toml"));
    fs::write(&manifest, text).unwrap();
    manifest
}

impl Chain {
    fn write_on(laptop: &SimulatedNode) -> Chain {
        let place = laptop.write_manifest(TRAINING);
        let pictures = place.with_file_name("pictures");
        fs::create_dir(&pictures).unwrap();
        for picture in 0..PICTURES {
            fs::write(pictures.join(format!("{picture}.png")), [picture as u8]).unwrap();
        }
        let test_inputs = "state = \"train.toml/best\"\npictures = \"pictures\"";
        let test_work = "kind = \"map\"\nunits = 3\ndivide = [\"pictures/*\"]";
        let one_unit = "kind = \"map\"\nunits = 1";
        let train_input = "state = \"data.toml/unit-0\"";
        Chain {
            data: write(&place, "data", r#""train", "300""#, "", one_unit),
            train: write(&place, "train", r#""measure", "400""#, train_input, TRAINING.work),
            test: write(&place, "test", r#""list", "400""#, test_inputs, test_work),
        }
    }

    /// Sends all of them, for a single machine.
    async fn send_to(&self, laptop: &SimulatedNode, machine: &str) -> [Arc<jobs::Job>; 3] {
        let data = laptop.start_from_on(&[machine], &self.data).await;
        let train = laptop.start_from_on(&[machine], &self.train).await;
        [data, train, laptop.start_from_on(&[machine], &self.test).await]
    }
}

/// A pc that takes half a second for a round, so that there is time for all to be left
/// there.
async fn laptop_and_a_pc_that_is(behaviour: Behaviour) -> (SimulatedNode, SimulatedNode) {
    let laptop = Machine::doomed("laptop").start().await;
    let pc = Machine { behaviour, speed: 800.0, ..Machine::doomed("pc") }.start().await;
    introduce(&laptop, &pc).await;
    (laptop, pc)
}

fn is_left(laptop: &SimulatedNode, job: &jobs::Job) -> bool {
    laptop.node.jobs.keepers.of(job.number).is_some_and(|keeper| keeper.is_ready)
}

async fn wait_until_all_are_left(laptop: &SimulatedNode, jobs: &[Arc<jobs::Job>]) {
    wait_until("the other machine to have them all", || {
        jobs.iter().all(|job| is_left(laptop, job) || job.has_ended())
    })
    .await;
}

/// Waits until the machine has come to the end of all that it can do by itself.
async fn wait_for_units(pc: &SimulatedNode, units: u32) {
    wait_until(&format!("{units} units"), || pc.units_begun() >= units).await;
    wait_until("the last to end", || !pc.node.queue.is_used_by_others()).await;
}

fn what_it_found(job: &jobs::Job) -> Vec<Vec<u8>> {
    let units = 0..job.manifest.units_per_round();
    units
        .map(|unit| fs::read(job.results.join(format!("unit-{unit}/inputs.json"))).unwrap())
        .collect()
}

fn drawn_by(job: &jobs::Job) -> Vec<u8> {
    fs::read(job.results.join("unit-0").join(STATE)).unwrap()
}

#[tokio::test]
async fn a_whole_chain_is_done_while_its_requester_is_away() {
    let (laptop, pc) = laptop_and_pc().await;
    let chain = Chain::write_on(&laptop);
    let undisturbed = chain.send_to(&laptop, "laptop").await;
    for job in &undisturbed {
        laptop.wait_for(job.number).await.unwrap();
    }
    let jobs = chain.send_to(&laptop, "pc").await;
    wait_until_all_are_left(&laptop, &jobs).await;
    assert!(!jobs[1].has_ended(), "this computer is too slow for this test");
    let news = "You can switch this machine off: pc goes on with jobs ";
    let overview = laptop.command(Request::ShowJobs).await.unwrap();
    assert!(overview.contains(news), "{overview}");

    let laptop = laptop.fall_asleep();
    wait_for_units(&pc, 1 + 8 + 3).await;
    let laptop = laptop.wake_up().await;
    for job in &jobs {
        laptop.wait_for(job.number).await.unwrap();
    }
    assert_eq!(pc.units_begun(), 1 + 8 + 3, "nothing is done twice");
    let jobs = jobs.map(|job| laptop.node.jobs.find(job.number).unwrap());
    assert_eq!(drawn_by(&jobs[0]), drawn_by(&undisturbed[0]));
    assert!(are_the_same(&jobs[1].results, &undisturbed[1].results));
    assert_eq!(what_it_found(&jobs[2]), what_it_found(&undisturbed[2]));
    assert!(has_said(&jobs[2], "unit 2 on pc: done without us (cpu)"));
    let credits = laptop.history_with(&pc).received;
    assert!((credits - (300.0 + 8.0 * 400.0 + 3.0 * 400.0)).abs() < 2.0, "{credits}");
    let names = || pc.node.errands.names_of(laptop.node.id);
    wait_until("the pc to forget them", || names().is_empty()).await;
}

/// The best network comes from a round that the pc has never seen.
#[tokio::test]
async fn the_best_network_reaches_the_next_job_even_if_it_was_made_elsewhere() {
    // There the network does not get any better.
    let (laptop, pc) = laptop_and_a_pc_that_is(Behaviour::SkipsTheWork).await;
    let train = laptop.start_job_on(&["laptop"], TRAINING).await;
    wait_until("two rounds", || done_so_far(&train) >= 2).await;
    train.cancel();
    train.progress.wait_for_the_end().await;
    let left = 8 - done_so_far(&train) as u32;
    let best = fs::read(train.results.join("best").join(STATE)).unwrap();
    laptop
        .command(Request::Resume {
            job: train.number,
            on: Some(vec!["pc".into()]),
            units: None,
            follow: false,
        })
        .await
        .unwrap();
    let next = crate::series::write_next_to(&train.path, "job.toml/best");
    let next = laptop.start_from_on(&["pc"], &next).await;
    wait_until_all_are_left(&laptop, std::slice::from_ref(&next)).await;
    let laptop = laptop.fall_asleep();
    wait_for_units(&pc, left + 1).await;
    let laptop = laptop.wake_up().await;
    laptop.wait_for(next.number).await.unwrap();
    assert_eq!(pc.units_begun(), left + 1);
    // It has left what it got.
    assert!(drawn_by(&next) == best);
}

#[tokio::test]
async fn nothing_is_lost_if_the_machine_starts_again_halfway() {
    let (laptop, pc) = laptop_and_pc().await;
    let chain = Chain::write_on(&laptop);
    let jobs = chain.send_to(&laptop, "pc").await;
    wait_until_all_are_left(&laptop, &jobs).await;
    let (requester, laptop) = (laptop.node.id, laptop.fall_asleep());
    // The data are there, and the training goes on by itself.
    let begun = pc.units_begun();
    wait_until("the pc to be alone", || pc.node.network.connected().is_empty()).await;
    wait_until("one more round", || pc.units_begun() >= begun.max(1) + 2).await;
    let pc = pc.crash_and_start_again().await;
    let is_done = |name: &str| {
        pc.node.errands.find(requester, name).is_some_and(|errand| errand.rounds_done() == 3)
    };
    let names = pc.node.errands.names_of(requester);
    wait_until("the last job", || is_done(names.last().unwrap())).await;
    let begun = pc.units_begun();
    assert!(begun <= 8 + 3, "{begun} units, although the data were there");
    let pc = pc.crash_and_start_again().await;
    let laptop = laptop.wake_up().await;
    // Both have a new address, and nothing here looks for machines.
    introduce(&laptop, &pc).await;
    for job in &jobs {
        laptop.wait_for(job.number).await.unwrap();
    }
    assert_eq!(pc.units_begun(), 0, "everything was done before");
}

/// What comes after it has begun with a network that we do not accept.
#[tokio::test]
async fn what_follows_a_job_that_we_refuse_is_done_again() {
    let (laptop, pc) = laptop_and_a_pc_that_is(Behaviour::HonestUntil(6)).await;
    let train = Job { verify: "check = [\"check\", \"0\"]", ..TRAINING };
    let train = laptop.start_job_on(&["pc"], train).await;
    let next = crate::series::write_next_to(&train.path, "job.toml/state");
    let next = laptop.start_from_on(&["pc"], &next).await;
    wait_until_all_are_left(&laptop, std::slice::from_ref(&next)).await;
    let laptop = laptop.fall_asleep();
    wait_for_units(&pc, 8 + 1).await;

    let laptop = laptop.wake_up().await;
    let train = laptop.node.jobs.find(train.number).unwrap();
    wait_to_hear(&train, "without what pc may have done by itself").await;
    for job in [train.number, next.number] {
        laptop.command(move_to(&["laptop"], job)).await.unwrap();
        laptop.wait_for(job).await.unwrap();
    }
    assert!(laptop.units_begun() > 1, "the last job too is done here");
    let next = laptop.node.jobs.find(next.number).unwrap();
    assert!(!has_said(&next, "done without us"), "{:?}", next.progress.report().lines);
}

/// If we had been here, the job would have begun with the new script.
#[tokio::test]
async fn a_job_whose_script_has_changed_in_the_meantime_is_done_again() {
    let (laptop, pc) = laptop_and_pc().await;
    let train = laptop.start_job_on(&["pc"], TRAINING).await;
    let next = crate::series::write_next_to(&train.path, "job.toml/best");
    let next = laptop.start_from_on(&["pc"], &next).await;
    wait_until_all_are_left(&laptop, std::slice::from_ref(&next)).await;
    let laptop = laptop.fall_asleep();
    wait_for_units(&pc, 8 + 1).await;
    fs::write(next.path.with_file_name("code").join("new.py"), "print(1)").unwrap();

    let laptop = laptop.wake_up().await;
    let done = laptop.wait_for(next.number).await.unwrap();
    let news = "this job goes on from unit 0, without what pc may have done by itself: its \
                scripts or inputs are no longer those that it began with";
    assert!(done.has_shown(news), "{:?}", done.lines);
    assert_eq!(pc.units_begun(), 8 + 1 + 1);
}

#[tokio::test]
async fn a_job_that_follows_one_that_goes_wrong_does_not_begin() {
    let laptop = Machine::doomed("laptop").start().await;
    // Its rounds take half a second.
    let pc = Machine { speed: 12.0, ..Machine::doomed("pc") }.start().await;
    introduce(&laptop, &pc).await;
    let work = TRAINING.work.replace("best = ", "patience = 5\nbest = ");
    let train = Job { run: r#"["diverge", "6"]"#, work: &work, ..TRAINING };
    let train = laptop.start_job_on(&["pc"], train).await;
    let next = crate::series::write_next_to(&train.path, "job.toml/best");
    let next = laptop.start_from_on(&["pc"], &next).await;
    wait_until_all_are_left(&laptop, std::slice::from_ref(&next)).await;
    assert!(!train.has_ended(), "this computer is too slow for this test");
    let laptop = laptop.fall_asleep();
    wait_for_units(&pc, 7).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(pc.units_begun(), 7);
    let laptop = laptop.wake_up().await;
    let error = laptop.wait_for(next.number).await.err().unwrap();
    assert_eq!(error, format!("it needs the results of job {}, which has failed", train.number));
    assert!(laptop.node.jobs.keepers.of(next.number).is_none());
}

#[tokio::test]
async fn only_what_can_be_done_in_the_same_place_is_left_there() {
    let (laptop, pc) = laptop_and_pc().await;
    let endless = TRAINING.work.replace("rounds = 8", "rounds = 1000");
    let train = laptop.start_job_on(&["pc"], Job { work: &endless, ..TRAINING }).await;
    let next = crate::series::write_next_to(&train.path, "job.toml/best");
    let elsewhere = laptop.start_from_on(&["laptop"], &next).await;
    // The first round may no longer be there when the training ends.
    edit(&next, "job.toml/best", "job.toml/round-0");
    let of_a_round = laptop.start_from_on(&["pc"], &next).await;
    edit(&next, "job.toml/round-0", "job.toml/best");
    let there = laptop.start_from_on(&["pc"], &next).await;
    wait_until("one of them to be there", || is_left(&laptop, &there)).await;
    assert!(!is_left(&laptop, &elsewhere) && !is_left(&laptop, &of_a_round));

    let_it_work_alone(&pc, "never").await;
    wait_until("the news from the pc", || !is_left(&laptop, &there)).await;
    let_it_work_alone(&pc, "24h").await;
    wait_until("the pc to have it again", || is_left(&laptop, &there)).await;
    // The job in front of it goes on here, so the pc cannot do the second one.
    laptop.command(move_to(&["laptop"], train.number)).await.unwrap();
    wait_until("the laptop to go on", || !is_left(&laptop, &there)).await;
    for job in [&train, &elsewhere, &of_a_round, &there] {
        job.cancel();
        job.progress.wait_for_the_end().await;
    }
}

/// It has no rounds, but takes just as long.
#[tokio::test]
async fn a_single_unit_goes_on_while_its_requester_is_away() {
    let (laptop, pc) = laptop_and_pc().await;
    let work = "kind = \"map\"\nunits = 1";
    let job = Job { run: r#"["draw", "3000"]"#, work, ..TRAINING };
    let job = laptop.start_job_on(&["pc"], job).await;
    wait_until("the pc to begin", || has_said(&job, "on pc: started")).await;
    laptop.freeze(Duration::from_millis(2500));
    laptop.wait_for(job.number).await.unwrap();
    assert_eq!(pc.units_begun(), 1);
}
