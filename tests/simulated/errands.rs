//! Trainings that go on while their requester is away.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use std::{fs, slice};

use mulo::commands::Request;
use mulo::errands::{Errand, Found, RoundDone};
use mulo::job::UnitFile;
use mulo::machine::Device;
use mulo::metrics;
use mulo::net::NodeId;
use mulo::net::protocol::{Conversation, Message, instead_of_an_answer};
use mulo::offers::Offer;
use mulo::quantity::{Alone, Size};
use mulo::runner::MachineInfo;
use mulo::runner::fake::{Behaviour, STATE};
use mulo::settings::Changes;
use rusqlite::Connection;
use serde_json::{Value, json};
use tokio::time::{Instant, sleep};

use crate::names::{OLD_VERSION, connect_again, connect_to, say};
use crate::notices::{wait_for_question, wait_to_be_asked};
use crate::page::Browser;
use crate::simulation::{
    FinishedJob, Job, Machine, SimulatedNode, SleepingMachine, done_so_far, has_said, introduce,
    remaining_error, wait_to_hear, wait_until, wait_until_seen, your_turn,
};
use crate::taking_back::{lend_again, take_back};

/// Each round takes a fifth of a second.
pub const TRAINING: Job = Job {
    run: r#"["measure", "400"]"#,
    work: "kind = \"rounds\"\nrounds = 8\nunits = 1\nstate = \"state.safetensors\"\n\
           best = \"lowest loss\"",
    limits: "cpus = 4",
    verify: "",
};

/// A laptop that sends trainings, and a pc of the same kind, so that the results are the
/// same wherever they are done. Both notice within a second when the other one leaves.
pub async fn laptop_and_pc() -> (SimulatedNode, SimulatedNode) {
    let laptop = Machine::doomed("laptop").start().await;
    let pc = Machine::doomed("pc").start().await;
    introduce(&laptop, &pc).await;
    (laptop, pc)
}

/// The only training that this requester has left on a machine.
fn errand_on(pc: &SimulatedNode, requester: NodeId) -> Option<Arc<Errand>> {
    let errands = &pc.node.errands;
    errands.find(requester, errands.names_of(requester).first()?)
}

/// Waits until so many rounds of it are done.
async fn wait_for_rounds(pc: &SimulatedNode, requester: NodeId, rounds: u32) {
    let are_done = || errand_on(pc, requester).is_some_and(|errand| errand.rounds_done() >= rounds);
    wait_until(&format!("{rounds} rounds"), are_done).await;
}

/// The rounds whose networks are still there, when it has done them all.
fn states_kept_by(pc: &SimulatedNode, requester: NodeId) -> Vec<u32> {
    let errand = errand_on(pc, requester).unwrap();
    let all = (0..8).find_map(|round| errand.since(round).ok());
    let Some(Found::Done { rounds, problem: None }) = all else {
        panic!("it should have done all of them");
    };
    let has_state = |done: &&RoundDone| done.results.iter().any(|file| file.path == STATE);
    rounds.iter().filter(has_state).map(|done| done.round).collect()
}

fn state_in(results: &Path, folder: &str) -> Vec<u8> {
    fs::read(results.join(folder).join(STATE)).unwrap()
}

/// Whether both have arrived at the same network, and at the same best one.
pub fn are_the_same(one: &Path, other: &Path) -> bool {
    ["state", "best"].iter().all(|folder| state_in(one, folder) == state_in(other, folder))
}

/// How many times our owner has seen what this round has printed.
fn times_seen(job: &FinishedJob, round: u32) -> usize {
    job.times_shown(&format!("round {round}, unit 0 on pc: measure: "))
}

#[tokio::test]
async fn a_training_goes_on_while_its_requester_is_away() {
    let (laptop, pc) = laptop_and_pc().await;
    let undisturbed = laptop.start_job_on(&["laptop"], TRAINING).await;
    laptop.wait_for(undisturbed.number).await.unwrap();
    let job = laptop.start_job_on(&["pc"], TRAINING).await;
    wait_until("two rounds", || done_so_far(&job) >= 2).await;

    let (requester, laptop) = (laptop.node.id, laptop.fall_asleep());
    wait_for_rounds(&pc, requester, 8).await;
    let laptop = laptop.wake_up().await;
    let done = laptop.wait_for(job.number).await.unwrap();
    assert!(are_the_same(&done.results, &undisturbed.results));
    assert_eq!(pc.units_begun(), 8, "no round is done twice");

    let without_us = done.done_before() as u32..8;
    assert!(without_us.len() <= 6 && !without_us.is_empty(), "{:?}", done.lines);
    assert_eq!(done.times_shown("on pc: done without us (cpu)"), without_us.len());
    assert!(without_us.clone().all(|round| times_seen(&done, round) == 1), "{:?}", done.lines);
    let job = laptop.node.jobs.find(job.number).unwrap();
    assert!((0..8).all(|round| metrics::average(&job, round, "loss").is_ok()));
    // What it did without us is worth as much as the rest.
    let credits = laptop.history_with(&pc).received;
    assert!((credits - 8.0 * 400.0).abs() < 1.0, "{credits}");
    wait_until("the pc to forget the job", || errand_on(&pc, requester).is_none()).await;
}

/// A round of a real training may leave gigabytes, and nobody needs them all.
#[tokio::test]
async fn only_the_last_network_and_the_best_one_wait_for_whoever_is_away() {
    let (laptop, pc) = laptop_and_pc().await;
    let job = laptop.start_job_on(&["pc"], TRAINING).await;
    wait_until("the first round", || done_so_far(&job) >= 1).await;
    let (requester, laptop) = (laptop.node.id, laptop.fall_asleep());
    wait_for_rounds(&pc, requester, 8).await;

    let kept = states_kept_by(&pc, requester);
    assert!(kept.contains(&7) && kept.len() <= 2, "{kept:?}");

    let laptop = laptop.wake_up().await;
    let done = laptop.wait_for(job.number).await.unwrap();
    assert!(kept.len() == 1 || done.has_shown(&format!("the best is round {}", kept[0])));
}

#[tokio::test]
async fn a_short_silence_costs_no_round() {
    let (laptop, pc) = laptop_and_pc().await;
    // Each round takes half a second.
    let job = laptop.start_job_on(&["pc"], Job { run: r#"["measure", "1000"]"#, ..TRAINING }).await;
    wait_until("the first round", || done_so_far(&job) >= 1).await;
    let before = Instant::now();
    laptop.freeze(Duration::from_millis(2500));
    let done = laptop.wait_for(job.number).await.unwrap();
    assert!(laptop.node.network.was_lost_since(pc.node.id, before));
    assert_eq!(pc.units_begun(), 8, "{:?}", done.lines);
    assert!((0..8).all(|round| times_seen(&done, round) == 1), "{:?}", done.lines);
}

/// One of the two trainings is between two rounds, so nobody is talking about it when the
/// laptop falls silent.
#[tokio::test]
async fn a_silence_between_two_rounds_costs_nothing_either() {
    let (laptop, pc) = laptop_and_pc().await;
    let waiting = laptop.start_job_on(&["pc"], TRAINING).await;
    wait_until("the first round", || done_so_far(&waiting) >= 1).await;
    // Each of its rounds takes a second and a half.
    let work = TRAINING.work.replace("rounds = 8", "rounds = 2");
    let long = Job { run: r#"["measure", "3000"]"#, work: &work, ..TRAINING };
    let long = laptop.start_job_on(&["pc"], long).await;
    laptop.command(Request::PutFirst { job: long.number }).await.unwrap();
    wait_until("the long one to start", || has_said(&long, "on pc: started")).await;

    let before = Instant::now();
    laptop.freeze(Duration::from_millis(2500));
    for (job, rounds) in [(waiting, 8), (long, 2)] {
        let done = laptop.wait_for(job.number).await.unwrap();
        assert!((0..rounds).all(|round| times_seen(&done, round) == 1), "{:?}", done.lines);
    }
    assert!(laptop.node.network.was_lost_since(pc.node.id, before));
    assert_eq!(pc.units_begun(), 8 + 2);
}

/// Otherwise it would take as long as for a computer that says nothing any more.
#[tokio::test]
async fn a_requester_that_closes_says_so_first() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;
    let job = laptop.start_job_on(&["pc"], TRAINING).await;
    wait_until("the first round", || done_so_far(&job) >= 1).await;
    laptop.close().await;
    wait_for_rounds(&pc, laptop.node.id, 8).await;

    let laptop = laptop.crash_and_start_again().await;
    laptop.wait_for(job.number).await.unwrap();
    assert_eq!(pc.units_begun(), 8, "the round that was running went on");
}

#[tokio::test]
async fn a_cancelled_job_does_not_go_on_alone() {
    let (laptop, pc) = laptop_and_pc().await;
    let endless = TRAINING.work.replace("rounds = 8", "rounds = 100");
    let endless = Job { work: &endless, ..TRAINING };
    let has_stopped =
        || errand_on(&pc, laptop.node.id).is_none() && !pc.node.queue.is_used_by_others();

    let job = laptop.start_job_on(&["pc"], endless).await;
    wait_until("the first round", || done_so_far(&job) >= 1).await;
    laptop.command(Request::Cancel { job: job.number }).await.unwrap();
    wait_until("the pc to hear it at once", has_stopped).await;

    // This time the pc cannot hear it before it is back.
    let job = laptop.start_job_on(&["pc"], endless).await;
    wait_until("the first round", || done_so_far(&job) >= 1).await;
    pc.freeze(Duration::from_secs(3));
    wait_until("the pc to be away", || !laptop.is_connected_to(&pc)).await;
    laptop.command(Request::Cancel { job: job.number }).await.unwrap();
    assert!(errand_on(&pc, laptop.node.id).is_some());
    wait_until("the pc to hear it later", has_stopped).await;
}

#[tokio::test]
async fn rounds_done_alone_are_checked_before_they_are_paid() {
    let laptop = Machine::doomed("laptop").start().await;
    // It is honest as long as somebody looks.
    let behaviour = Behaviour::HonestUntil(2);
    let pc = Machine { behaviour, speed: 60.0, ..Machine::named("pc") }.start().await;
    introduce(&laptop, &pc).await;
    // Each round takes half a second there, and halves the distance.
    let training =
        Job { run: r#"["measure", "30"]"#, verify: "check = [\"check\", \"0\"]", ..TRAINING };
    let job = laptop.start_job_on(&["pc"], training).await;
    wait_until("two rounds", || done_so_far(&job) >= 2).await;
    let (requester, laptop) = (laptop.node.id, laptop.fall_asleep());
    wait_for_rounds(&pc, requester, 8).await;

    let laptop = laptop.wake_up().await;
    let job = laptop.node.jobs.find(job.number).unwrap();
    let news = "this job goes on from round 2, without what pc may have done by itself: in round 7, \
                the job's check refuses it: training did not help";
    wait_to_hear(&job, news).await;
    assert!(laptop.history_with(&pc).received <= 2.0 * 30.0 + 1.0, "only two rounds are paid");
    assert!(!job.results.join("round-7").exists());

    laptop.command(move_to(&["laptop"], job.number)).await.unwrap();
    let done = laptop.wait_for(job.number).await.unwrap();
    assert_eq!(done.units_started_on("laptop"), 6, "{:?}", done.lines);
    assert!(remaining_error(&done.results) < 0.2);
}

/// The other machine is back, but has nothing that we could use.
#[tokio::test]
async fn a_training_goes_on_without_rounds_that_make_no_sense() {
    let elsewhere = Machine::named("elsewhere").start().await;
    let store = &elsewhere.node.store;
    let (hash, size) = store.add(&br#"{"lost": 0, "lines": [], "unfinished": []}"#[..]).unwrap();
    let printed = UnitFile { path: "printed".into(), hash, size };
    let machine = json!({"device": "cpu", "kind": "pc", "speed": 1.0});
    let without_a_state = |round: u32| {
        json!({"Rounds": {"done": [{
            "round": round, "machine": machine, "results": [], "seconds": 1.0, "printed": printed,
        }]}})
    };
    let answers = [
        (json!({"Refuse": {"reason": "I have been away too"}}), "I have been away too"),
        (json!("Started"), "it said something out of place"),
        (json!({"StillRunning": {"round": 99, "machine": machine}}), "nobody needs round 99"),
        (without_a_state(1), "it says that it has done other rounds than those that are missing"),
        (without_a_state(0), "round 0 has left no state, state.safetensors"),
    ];
    for (answer, reason) in answers {
        let laptop = Machine::named("laptop").start().await;
        let (us, connection) = connect_to(&laptop).await;
        let job = laptop.start_job_on(&["friend"], TRAINING).await.number;
        laptop.node.jobs.keepers.entrust(job, us.id(), "measure-1").unwrap();
        connection.close(0u32.into(), b"");
        let laptop = laptop.fall_asleep().wake_up().await;

        let connection = connect_again(&us, &laptop).await;
        say(&connection, br#"{"name": "friend", "lent_for": null, "alone": "24h", "revision": 3}"#)
            .await;
        let is_the_question = |message: &Message| matches!(message, Message::Collect { job, from: 0 } if job == "measure-1");
        let mut conversation = wait_for_question(&connection, is_the_question).await;
        conversation.say(&serde_json::from_value(answer).unwrap()).await.unwrap();
        if conversation.hand_over(&[], store).await.is_ok() {
            conversation.hand_over(slice::from_ref(&printed), store).await.unwrap();
        }
        let job = laptop.node.jobs.find(job).unwrap();
        let news = format!(
            "this job goes on from round 0, without what friend may have done by itself: {reason}"
        );
        wait_to_hear(&job, &news).await;
        wait_until("the end of this", || laptop.node.jobs.keepers.of(job.number).is_none()).await;
    }
}

/// Another friend of the same machine may know what it is called.
#[tokio::test]
async fn nobody_else_can_take_or_stop_a_training() {
    let (laptop, pc) = laptop_and_pc().await;
    let job = laptop.start_job_on(&["pc"], TRAINING).await;
    wait_until("the first round", || done_so_far(&job) >= 1).await;
    let name = laptop.node.jobs.keepers.of(job.number).unwrap().name;

    let (_us, connection) = connect_to(&pc).await;
    let talk = async || {
        let (to, from) = connection.open_bi().await.unwrap();
        Conversation::new(from, to, Arc::default())
    };
    let mut conversation = talk().await;
    conversation.say(&Message::Collect { job: name.clone(), from: 0 }).await.unwrap();
    let error = conversation.hear().await.map(instead_of_an_answer).unwrap().to_string();
    assert_eq!(error, "it no longer has this job");
    let mut conversation = talk().await;
    conversation.say(&Message::ShowErrands).await.unwrap();
    let answer = conversation.hear().await.unwrap();
    assert!(matches!(&answer, Message::Errands(names) if names.is_empty()), "{answer:?}");
    drop(conversation);
    // It can only speak about its own.
    let mut conversation = talk().await;
    conversation.say(&Message::ShowErrands).await.unwrap();
    conversation.say(&Message::KeepErrands(Vec::new())).await.unwrap();
    drop(conversation);

    laptop.wait_for(job.number).await.unwrap();
    assert_eq!(pc.units_begun(), 8);
}

/// It could not understand them, so it stops as soon as we leave.
#[tokio::test]
async fn a_machine_with_an_older_version_gets_no_instructions() {
    let laptop = Machine::named("laptop").start().await;
    let (_us, connection) = connect_to(&laptop).await;
    say(&connection, OLD_VERSION).await;
    let job = laptop.start_job_on(&["friend"], TRAINING).await;
    let mut conversation = wait_to_be_asked(&connection).await;
    conversation.say(&your_turn(1000.0)).await.unwrap();
    let Message::Run(unit) = conversation.hear().await.unwrap() else { panic!("not a unit") };
    assert_eq!(unit.errand, None);
    assert_eq!(laptop.node.jobs.keepers.of(job.number), None);
}

/// Our owner chooses other machines for a job, or any if there are none.
pub fn move_to(machines: &[&str], job: u32) -> Request {
    let on = machines.iter().map(ToString::to_string).collect();
    Request::Move { job, on, start_again: false }
}

/// Nobody has to be there for that.
#[tokio::test]
async fn a_training_that_goes_on_alone_gives_way_to_the_owner_of_the_machine() {
    let (laptop, pc) = laptop_and_pc().await;
    let job = laptop.start_job_on(&["pc"], TRAINING).await;
    wait_until("the first round", || done_so_far(&job) >= 1).await;
    let (requester, laptop) = (laptop.node.id, laptop.fall_asleep());
    wait_for_rounds(&pc, requester, 3).await;
    take_back(&pc, "0s").await;
    wait_until("the machine to be free", || !pc.node.queue.is_used_by_others()).await;
    let rounds = errand_on(&pc, requester).unwrap().rounds_done();
    let begun = pc.units_begun();
    assert!((rounds..=rounds + 1).contains(&begun), "{begun} rounds, and {rounds} are done");
    sleep(Duration::from_millis(500)).await;
    assert_eq!(pc.units_begun(), begun, "nothing starts any more");

    lend_again(&pc).await;
    wait_for_rounds(&pc, requester, 8).await;
    let again = begun - rounds;
    assert_eq!(pc.units_begun(), 8 + again, "only the round that was running is done again");
    laptop.wake_up().await.wait_for(job.number).await.unwrap();
}

/// What is good about it is not lost, and others can do the rest.
#[tokio::test]
async fn a_machine_that_breaks_down_alone_says_why() {
    let laptop = Machine::doomed("laptop").start().await;
    let pc = Machine { behaviour: Behaviour::BreaksDownAt(4), ..Machine::named("pc") };
    let pc = pc.start().await;
    introduce(&laptop, &pc).await;
    let job = laptop.start_job_on(&["pc"], TRAINING).await;
    wait_until("the first round", || done_so_far(&job) >= 1).await;
    laptop.command(move_to(&[], job.number)).await.unwrap();
    let laptop = laptop.fall_asleep();
    wait_until("the pc to try twice", || pc.units_begun() == 4 + 2).await;

    let done = laptop.wake_up().await.wait_for(job.number).await.unwrap();
    let news = "pc could not do more by itself: round 4 went wrong: the disk is broken";
    assert!(done.has_shown(news), "{:?}", done.lines);
    assert_eq!(done.times_shown(news), 1);
    // It may have started one of them as a second opinion.
    assert_eq!(done.times_shown("on laptop: measure: "), 4, "{:?}", done.lines);
}

/// Otherwise it would spend the whole night on a network that is of no use.
#[tokio::test]
async fn a_training_that_goes_wrong_alone_stops_there() {
    let laptop = Machine::doomed("laptop").start().await;
    // Each round takes two fifths of a second.
    let pc = Machine { speed: 10.0, ..Machine::named("pc") }.start().await;
    introduce(&laptop, &pc).await;
    let work = format!("{}\npatience = 5", TRAINING.work);
    let diverging = Job { run: r#"["diverge", "4"]"#, work: &work, ..TRAINING };
    let job = laptop.start_job_on(&["pc"], diverging).await;
    wait_until("the first round", || done_so_far(&job) >= 1).await;
    let (requester, laptop) = (laptop.node.id, laptop.fall_asleep());
    wait_for_rounds(&pc, requester, 5).await;

    let laptop = laptop.wake_up().await;
    let error = laptop.wait_for(job.number).await.err().unwrap();
    assert!(error.contains("because the loss of round 4 is NaN"), "{error}");
    assert_eq!(pc.units_begun(), 5);
    let job = laptop.node.jobs.find(job.number).unwrap();
    assert_eq!(done_so_far(&job), 4, "the others are good");
    assert!(laptop.history_with(&pc).received > 0.0, "it was not the fault of the pc");
    wait_until("the pc to forget the job", || errand_on(&pc, requester).is_none()).await;
}

#[tokio::test]
async fn a_training_that_no_longer_improves_ends_even_if_nobody_watches() {
    let (laptop, pc) = laptop_and_pc().await;
    let work = TRAINING.work.replace("rounds = 8", "rounds = 100\npatience = 3");
    let training = Job { work: &work, ..TRAINING };
    let undisturbed = laptop.start_job_on(&["laptop"], training).await;
    laptop.wait_for(undisturbed.number).await.unwrap();
    let job = laptop.start_job_on(&["pc"], training).await;
    wait_until("the first round", || done_so_far(&job) >= 1).await;

    let (requester, laptop) = (laptop.node.id, laptop.fall_asleep());
    let rounds = done_so_far(&undisturbed) as u32;
    wait_for_rounds(&pc, requester, rounds).await;
    let laptop = laptop.wake_up().await;
    let done = laptop.wait_for(job.number).await.unwrap();
    assert!(are_the_same(&done.results, &undisturbed.results));
    assert!(done.has_shown(&format!("so the training ends here, after {rounds} of 100 rounds")));
    assert_eq!(pc.units_begun(), rounds);
}

#[tokio::test]
async fn a_training_goes_on_elsewhere_if_it_was_its_machine_that_left() {
    let laptop = Machine::doomed("laptop").start().await;
    let pc = Machine::fast("pc").start().await;
    introduce(&laptop, &pc).await;
    // A round takes a second on the laptop, and a twentieth of it on the pc.
    let work = TRAINING.work.replace("rounds = 8", "rounds = 20");
    let job = laptop.start_job(Job { run: r#"["measure", "2000"]"#, work: &work, ..TRAINING });
    wait_until("most of the rounds", || done_so_far(&job) >= 17).await;
    pc.pull_the_plug();
    let job = laptop.wait_for(job.number).await.unwrap();
    assert!(job.has_shown("pc has been out of reach for 4 seconds"), "{:?}", job.lines);
    assert!(job.units_started_on("laptop") <= 3, "{:?}", job.lines);
    assert!(job.has_shown("round 19, unit 0 on"), "{:?}", job.lines);
}

/// It was us who were away, so the pc may have done a lot in the meantime.
#[tokio::test]
async fn whoever_was_away_waits_for_the_machine_that_has_the_training() {
    let (laptop, pc) = laptop_and_pc().await;
    let job = laptop.start_job_on(&["pc"], TRAINING).await;
    wait_until("the first round", || done_so_far(&job) >= 1).await;
    laptop.command(move_to(&[], job.number)).await.unwrap();
    let laptop = laptop.fall_asleep();
    pc.pull_the_plug();

    let laptop = laptop.wake_up().await;
    let job = laptop.node.jobs.find(job.number).unwrap();
    // By then, it would have given up a machine that has left us.
    let news =
        "waiting for pc: it can go on with this job by itself. To go on elsewhere from round";
    wait_to_hear(&job, news).await;
    assert_eq!(job.describe(), "waiting for pc, which can go on by itself");
    assert!(!has_said(&job, "on laptop: started") && job.time_left().is_none());
    let shown = laptop.command(Request::ShowJobs).await.unwrap();
    assert!(!shown.contains("now on pc") && !shown.contains("switch this machine off"), "{shown}");

    let answer = laptop.command(move_to(&[], job.number)).await.unwrap();
    let done = laptop.wait_for(job.number).await.unwrap();
    assert_eq!(done.units_started_on("laptop"), 8 - done.done_before());
    let news = format!("It goes on from round {}. What pc may have done", done.done_before());
    assert!(answer.contains(&news), "{answer}");
}

#[tokio::test]
async fn our_owner_knows_when_this_machine_can_be_switched_off() {
    let (laptop, pc) = laptop_and_pc().await;
    let browser = Browser::open(&laptop).await;
    assert_eq!(browser.status().await["leaving"], Value::Null);
    let endless = TRAINING.work.replace("rounds = 8", "rounds = 1000");
    let endless = Job { work: &endless, ..TRAINING };
    let there = laptop.start_job_on(&["pc"], endless).await;
    let shows = async |what: &str| {
        let jobs = laptop.command(Request::ShowJobs).await.unwrap();
        jobs.contains(what) && browser.status().await["leaving"] == what
    };
    let news = "You can switch this machine off: pc goes on with job 1 by itself.";
    wait_until_seen("the good news", || shows(news)).await;

    let here = laptop.start_job_on(&["laptop"], endless).await;
    let news = "If you switch this machine off, pc goes on with job 1 by itself. Job 2 waits until \
                it is back.";
    wait_until_seen("the other news", || shows(news)).await;

    pc.pull_the_plug();
    let says_nothing = async || browser.status().await["leaving"] == Value::Null;
    wait_until_seen("the pc to be away", says_nothing).await;
    for job in [there, here] {
        assert!(!job.has_ended());
        job.cancel();
        job.progress.wait_for_the_end().await;
    }
}

#[tokio::test]
async fn nobody_goes_on_with_a_training_before_having_its_files() {
    let laptop = Machine::named("laptop").start().await;
    let browser = Browser::open(&laptop).await;
    let (_us, connection) = connect_to(&laptop).await;
    say(&connection, br#"{"name": "friend", "lent_for": null, "alone": "24h", "revision": 3}"#)
        .await;
    let job = laptop.start_job_on(&["friend"], TRAINING).await;
    let is_this = |message: &Message| matches!(message, Message::AskForOffer(_));
    let mut question = wait_for_question(&connection, is_this).await;
    let machine = MachineInfo { device: Device::Cpu, kind: "pc".into(), speed: 1.0 };
    let offer = Offer { machine, share: 1.0, cpus: 4, memory: Size::gigabytes(16) };
    question.say(&Message::Offer(offer)).await.unwrap();
    let mut conversation = wait_to_be_asked(&connection).await;
    conversation.say(&your_turn(1.0)).await.unwrap();
    let Message::Run(unit) = conversation.hear().await.unwrap() else { panic!("it does not") };
    assert!(unit.errand.is_some() && laptop.node.jobs.keepers.of(job.number).is_some());
    assert_eq!(browser.status().await["leaving"], Value::Null);

    conversation.fetch_missing(&[], &laptop.node.store).await.unwrap();
    conversation.say(&Message::Started).await.unwrap();
    let news = "You can switch this machine off: friend goes on with job 1 by itself.";
    wait_until_seen("the good news", async || browser.status().await["leaving"] == news).await;
}

/// The laptop is too small for the job, so nobody could take the place of the pc.
#[tokio::test]
async fn a_machine_that_was_given_up_can_still_come_back() {
    let laptop = Machine { cpus: 2, ..Machine::doomed("laptop") }.start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;
    let job = laptop.start_job(TRAINING);
    wait_until("the first round", || done_so_far(&job) >= 1).await;
    // The news should come after five seconds, but a busy computer needs longer.
    pc.freeze(Duration::from_secs(10));
    wait_to_hear(&job, "so other machines may go on from round").await;
    let done = laptop.wait_for(job.number).await.unwrap();
    assert_eq!(pc.units_begun(), 8, "{:?}", done.lines);
}

/// Both have been switched off in the meantime. In a simulation they get other addresses, so
/// they need help to find each other.
pub async fn come_back_to(pc: &SimulatedNode, laptop: SleepingMachine) -> SimulatedNode {
    let laptop = laptop.wake_up().await;
    introduce(&laptop, pc).await;
    laptop
}

/// Changes what a machine has written down about the only training that it keeps.
fn change_the_notebook(folder: &Path, change: &str) {
    let notebook = Connection::open(folder.join("errands.sqlite")).unwrap();
    assert_eq!(notebook.execute(change, []).unwrap(), 1);
}

/// The owner of a machine decides for how long it goes on with trainings by itself.
pub async fn let_it_work_alone(machine: &SimulatedNode, time: &str) {
    let changes = Changes { alone: Some(time.parse().unwrap()), ..Changes::default() };
    machine.command(Request::Share(changes)).await.unwrap();
}

/// Its owner closes it, or the power is cut.
#[tokio::test]
async fn a_machine_that_restarts_loses_only_the_running_round() {
    for closes in [true, false] {
        let (laptop, pc) = laptop_and_pc().await;
        let undisturbed = laptop.start_job_on(&["laptop"], TRAINING).await;
        laptop.wait_for(undisturbed.number).await.unwrap();
        let job = laptop.start_job_on(&["pc"], TRAINING).await;
        wait_until("the first round", || done_so_far(&job) >= 1).await;
        let (requester, laptop) = (laptop.node.id, laptop.fall_asleep());
        wait_for_rounds(&pc, requester, 4).await;

        let errand = errand_on(&pc, requester).unwrap();
        if closes {
            pc.close().await;
        }
        let pc = pc.crash_and_start_again().await;
        let done = errand.rounds_done();
        wait_for_rounds(&pc, requester, 8).await;
        // If the power is cut right after a round, it may not be on the disk yet.
        let lost = pc.units_begun() - (8 - done);
        assert!(lost <= u32::from(!closes), "{lost} rounds were lost");

        let laptop = come_back_to(&pc, laptop).await;
        let done = laptop.wait_for(job.number).await.unwrap();
        assert!(are_the_same(&done.results, &undisturbed.results));
        assert!((1..8).all(|round| times_seen(&done, round) <= 1), "{:?}", done.lines);
        wait_until("the pc to forget the job", || errand_on(&pc, requester).is_none()).await;
        let pc = pc.crash_and_start_again().await;
        assert!(errand_on(&pc, requester).is_none(), "it has to forget it for good");
    }
}

/// Someone switches both off for the night, and only this one on again.
#[tokio::test]
async fn a_machine_that_left_first_goes_on_when_it_is_back() {
    let (laptop, pc) = laptop_and_pc().await;
    let job = laptop.start_job_on(&["pc"], TRAINING).await;
    wait_until("the first round", || done_so_far(&job) >= 1).await;
    pc.close().await;
    let (requester, laptop) = (laptop.node.id, laptop.fall_asleep());
    let pc = pc.crash_and_start_again().await;
    wait_for_rounds(&pc, requester, 8).await;
    let laptop = come_back_to(&pc, laptop).await;
    let done = laptop.wait_for(job.number).await.unwrap();
    assert_eq!(pc.units_begun() as usize, 8 - done.done_before(), "{:?}", done.lines);
}

/// Both may have been switched off, and the laptop has the last word on what to do.
#[tokio::test]
async fn a_machine_that_restarts_waits_a_moment_for_its_requester() {
    let laptop = Machine::doomed("laptop").start().await;
    // It waits for two times ten seconds.
    let pc = Machine { longest_silence: Duration::from_secs(10), ..Machine::named("pc") };
    let pc = pc.start().await;
    introduce(&laptop, &pc).await;
    let job = laptop.start_job_on(&["pc"], TRAINING).await;
    wait_until("the first round", || done_so_far(&job) >= 1).await;
    let requester = laptop.node.id;
    laptop.close().await;
    let laptop = laptop.fall_asleep();
    wait_for_rounds(&pc, requester, 3).await;
    pc.close().await;
    let pc = pc.crash_and_start_again().await;
    sleep(Duration::from_secs(1)).await;
    assert!(errand_on(&pc, requester).is_some() && pc.units_begun() == 0);

    let laptop = come_back_to(&pc, laptop).await;
    let done = laptop.wait_for(job.number).await.unwrap();
    assert!(done.has_shown("on pc: done without us (cpu)"), "{:?}", done.lines);
}

#[tokio::test]
async fn nobody_works_alone_for_longer_than_the_owner_wants() {
    let (laptop, pc) = laptop_and_pc().await;
    let_it_work_alone(&pc, "1s").await;
    let work = TRAINING.work.replace("rounds = 8", "rounds = 30");
    let job = laptop.start_job_on(&["pc"], Job { work: &work, ..TRAINING }).await;
    wait_until("the first round", || done_so_far(&job) >= 1).await;
    let (requester, laptop) = (laptop.node.id, laptop.fall_asleep());
    let is_free = || !pc.node.queue.is_used_by_others();
    let is_over = || {
        let errand = errand_on(&pc, requester).unwrap();
        matches!(errand.since(errand.rounds_done()), Ok(Found::Done { problem: Some(_), .. }))
    };
    wait_until("the pc to stop", || is_over() && is_free()).await;
    let begun = pc.units_begun();
    assert!(begun < 30, "it did all of them");
    sleep(Duration::from_millis(500)).await;
    assert_eq!(pc.units_begun(), begun);

    // Starting again does not give it more time.
    let pc = pc.crash_and_start_again().await;
    sleep(Duration::from_millis(3000)).await;
    assert_eq!(pc.units_begun(), 0);
    let laptop = come_back_to(&pc, laptop).await;
    let done = laptop.wait_for(job.number).await.unwrap();
    let news = "pc could not do more by itself: its owner lets it go on alone for 1s at most";
    assert_eq!(done.times_shown(news), 1, "{:?}", done.lines);
    assert!(done.has_shown("on pc: done without us (cpu)"));
}

/// The time passes also while the training waits for its turn.
#[tokio::test]
async fn a_training_that_waits_alone_does_not_wait_for_ever() {
    let (laptop, pc) = laptop_and_pc().await;
    let job = laptop.start_job_on(&["pc"], TRAINING).await;
    wait_until("the first round", || done_so_far(&job) >= 1).await;
    let (requester, _laptop) = (laptop.node.id, laptop.fall_asleep());
    wait_for_rounds(&pc, requester, 3).await;
    take_back(&pc, "0s").await;
    wait_until("the machine to be free", || !pc.node.queue.is_used_by_others()).await;
    let_it_work_alone(&pc, "1s").await;
    let begun = pc.units_begun();
    sleep(Duration::from_millis(2000)).await;
    lend_again(&pc).await;
    sleep(Duration::from_millis(3000)).await;
    assert_eq!(pc.units_begun(), begun);
}

#[tokio::test]
async fn an_owner_can_refuse_to_work_for_whoever_is_away() {
    let (laptop, pc) = laptop_and_pc().await;
    let_it_work_alone(&pc, "never").await;
    let is_known = || laptop.node.network.time_alone_on(pc.node.id) == Some(Alone::Never);
    wait_until("the laptop to know", is_known).await;
    let job = laptop.start_job_on(&["pc"], TRAINING).await;
    wait_until("the first round", || done_so_far(&job) >= 1).await;
    assert_eq!(laptop.node.jobs.keepers.of(job.number), None);
    let shown = laptop.command(Request::ShowJobs).await.unwrap();
    assert!(!shown.contains("switch this machine off"), "{shown}");
    let (requester, laptop) = (laptop.node.id, laptop.fall_asleep());
    wait_until("the machine to be free", || !pc.node.queue.is_used_by_others()).await;
    assert!(errand_on(&pc, requester).is_none());
    laptop.wake_up().await.wait_for(job.number).await.unwrap();
}

/// The laptop may be away for weeks, and the pc be switched off every night.
#[tokio::test]
async fn results_wait_until_they_are_collected() {
    let (laptop, pc) = laptop_and_pc().await;
    let undisturbed = laptop.start_job_on(&["laptop"], TRAINING).await;
    laptop.wait_for(undisturbed.number).await.unwrap();
    let job = laptop.start_job_on(&["pc"], TRAINING).await;
    wait_until("the first round", || done_so_far(&job) >= 1).await;
    let (requester, laptop) = (laptop.node.id, laptop.fall_asleep());
    wait_for_rounds(&pc, requester, 8).await;
    let kept = states_kept_by(&pc, requester);
    pc.close().await;
    let pc = pc.crash_and_start_again().await;
    assert_eq!(states_kept_by(&pc, requester), kept);

    // The files of others need all the room that there is.
    let hash = "0".repeat(64).parse().unwrap();
    let largest = UnitFile { path: "in/all".into(), hash, size: Size::gigabytes(1).0 };
    assert!(pc.node.store.reserve(&[largest]).is_err(), "nothing protects the results");
    let laptop = come_back_to(&pc, laptop).await;
    let done = laptop.wait_for(job.number).await.unwrap();
    assert!(are_the_same(&done.results, &undisturbed.results));
    assert_eq!(pc.units_begun(), 0, "{:?}", done.lines);
    wait_until("the pc to forget the job", || errand_on(&pc, requester).is_none()).await;
}

#[tokio::test]
async fn results_that_nobody_collects_go_away_after_a_month() {
    let (laptop, pc) = laptop_and_pc().await;
    let job = laptop.start_job_on(&["pc"], TRAINING).await;
    wait_until("the first round", || done_so_far(&job) >= 1).await;
    let (requester, _laptop) = (laptop.node.id, laptop.fall_asleep());
    wait_for_rounds(&pc, requester, 8).await;
    pc.close().await;
    let folder = pc.node.folder.clone();
    let pc = pc.fall_asleep();
    let away_for = |days: u32| {
        format!(
            "UPDATE errands SET progress = json_set(progress, '$.alone_since', \
             strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-{days} days'))"
        )
    };
    change_the_notebook(&folder, &away_for(29));
    let pc = pc.wake_up().await;
    sleep(Duration::from_millis(3000)).await;
    // This is longer than it may work alone, but there was nothing left to do.
    assert!(!states_kept_by(&pc, requester).is_empty());
    pc.close().await;
    let pc = pc.fall_asleep();
    change_the_notebook(&folder, &away_for(31));
    let pc = pc.wake_up().await;
    wait_until("the pc to forget the job", || errand_on(&pc, requester).is_none()).await;
}

/// What is not whole any more is of no use, and the laptop does it again.
#[tokio::test]
async fn a_machine_that_has_lost_a_file_forgets_the_training() {
    let (laptop, pc) = laptop_and_pc().await;
    let job = laptop.start_job_on(&["pc"], TRAINING).await;
    wait_until("the first round", || done_so_far(&job) >= 1).await;
    let (requester, laptop) = (laptop.node.id, laptop.fall_asleep());
    wait_for_rounds(&pc, requester, 8).await;
    let errand = errand_on(&pc, requester).unwrap();
    let Ok(Found::Done { rounds, .. }) = errand.since(7) else { panic!("it is not there") };
    pc.close().await;
    fs::remove_file(pc.node.store.path(rounds[0].printed.hash)).unwrap();
    let pc = pc.crash_and_start_again().await;
    wait_until("the pc to forget the job", || errand_on(&pc, requester).is_none()).await;
    let laptop = come_back_to(&pc, laptop).await;
    laptop.wait_for(job.number).await.unwrap();
}

/// Otherwise our owner would find out only when they are back.
#[tokio::test]
async fn our_owner_knows_when_a_machine_would_stop_too_early() {
    let (laptop, pc) = laptop_and_pc().await;
    let_it_work_alone(&pc, "1m").await;
    let endless = TRAINING.work.replace("rounds = 8", "rounds = 1000");
    let job = laptop.start_job_on(&["pc"], Job { work: &endless, ..TRAINING }).await;
    let news = "pc goes on with job 1 by itself. But pc stops after 1m, and job 1 needs longer.";
    let knows = async || laptop.command(Request::ShowJobs).await.unwrap().contains(news);
    wait_until_seen("the warning", knows).await;
    job.cancel();
    job.progress.wait_for_the_end().await;
}
