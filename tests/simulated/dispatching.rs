//! Where the trainings go that only one machine at a time can do.

use std::collections::BTreeSet;
use std::fs;
use std::sync::Arc;
use std::time::Duration;

use mulo::jobs;
use mulo::machine::Device;
use mulo::net::protocol::Message;
use mulo::net::speed::Line;
use mulo::offers::Offer;
use mulo::quantity::Size;
use mulo::runner::MachineInfo;
use mulo::runner::fake::Behaviour;
use tokio::time::{Instant, sleep};

use crate::names::{OLD_VERSION, connect_to, say};
use crate::notices::{wait_for_question, wait_to_be_asked};
use crate::simulation::{
    FinishedJob, Job, Machine, SimulatedNode, done_so_far, has_said, introduce, wait_until,
    your_turn,
};

/// Each round takes a fifth of a second on a common machine, and all of it.
const TRAINING: Job = Job {
    run: r#"["train", "400"]"#,
    work: "kind = \"rounds\"\nrounds = 5\nunits = 1\nstate = \"state.safetensors\"",
    limits: "cpus = 4",
    verify: "",
};
/// Its first round goes on until it is cancelled.
const ENDLESS: Job = Job { run: r#"["train", "1000000"]"#, ..TRAINING };

async fn wait_for_all(machine: &SimulatedNode, jobs: &[Arc<jobs::Job>]) -> Vec<FinishedJob> {
    let mut finished = Vec::new();
    for job in jobs {
        finished.push(machine.wait_for(job.number).await.unwrap());
    }
    finished
}

fn waits_for(job: &jobs::Job, first: &jobs::Job, machine: &str) -> bool {
    has_said(job, &format!("waiting for job {}, which comes first on {machine}", first.number))
}

#[tokio::test]
async fn trainings_go_to_the_fast_machine_one_after_the_other() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::fast("pc").start().await;
    introduce(&laptop, &pc).await;

    // The laptop would need a second for each, and the pc needs half of it.
    let training = Job { run: r#"["train", "4000"]"#, ..TRAINING };
    let jobs = [(); 3].map(|()| laptop.start_job(training));
    wait_until("the last one to wait", || waits_for(&jobs[2], &jobs[1], "pc")).await;
    assert_eq!(jobs[2].describe(), format!("waiting for job {}", jobs[1].number));
    for (first, next) in jobs.iter().zip(&jobs[1..]) {
        wait_until("the next one to start", || has_said(next, "on pc: started")).await;
        assert_eq!(done_so_far(first), 5, "they take turns instead");
        assert!(!next.describe().contains("waiting"), "{}", next.describe());
    }
    for job in wait_for_all(&laptop, &jobs).await {
        assert_eq!(job.units_started_on("pc"), 5, "{:?}", job.lines);
        let has_waited_only_for_others =
            job.times_shown("waiting for") == job.times_shown("which comes first on pc");
        assert!(has_waited_only_for_others, "{:?}", job.lines);
    }
}

#[tokio::test]
async fn trainings_on_equal_machines_stay_where_they_are() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine { kind: "pc", ..Machine::named("pc") }.start().await;
    let tablet = Machine { kind: "tablet", ..Machine::named("tablet") }.start().await;
    introduce(&laptop, &pc).await;
    introduce(&laptop, &tablet).await;

    let jobs = [(); 3].map(|()| laptop.start_job(TRAINING));
    let mut machines = BTreeSet::new();
    for job in wait_for_all(&laptop, &jobs).await {
        let has_all = |name: &&str| job.units_started_on(name) == 5;
        machines.extend(["laptop", "pc", "tablet"].into_iter().filter(has_all));
        assert!(!job.has_shown("moving"), "{:?}", job.lines);
    }
    assert_eq!(machines.len(), 3, "{machines:?}");
}

/// Otherwise our owner would see it nowhere now and then.
#[tokio::test]
async fn a_training_is_on_its_machine_also_between_two_rounds() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::fast("pc").start().await;
    introduce(&laptop, &pc).await;
    let work = TRAINING.work.replace("rounds = 5", "rounds = 10000");
    let job = laptop.start_job(Job { work: &work, ..TRAINING });
    wait_until("it to start", || !job.runs_on().is_empty()).await;
    let mut times_between = 0;
    while times_between < 5 {
        let is_between = job.runs_on().is_empty();
        let machines = laptop.node.dispatcher.machines_of(&job);
        assert_eq!(laptop.node.names_of(&machines), ["pc"], "{}", job.describe());
        times_between += u32::from(is_between);
        sleep(Duration::from_millis(1)).await;
    }
    job.cancel();
    job.progress.wait_for_the_end().await;
    assert!(laptop.node.dispatcher.machines_of(&job).is_empty());
}

/// Also if our owner has chosen it, and even if another one is free.
#[tokio::test]
async fn trainings_sent_to_the_same_machine_go_one_after_the_other() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine { kind: "pc", ..Machine::named("pc") }.start().await;
    introduce(&laptop, &pc).await;

    let mut jobs = Vec::new();
    for _ in 0..3 {
        jobs.push(laptop.start_job_on(&["pc"], TRAINING).await);
    }
    for (first, next) in jobs.iter().zip(&jobs[1..]) {
        wait_until("the next one to start", || has_said(next, "on pc: started")).await;
        assert_eq!(done_so_far(first), 5, "they take turns instead");
        assert!(waits_for(next, first, "pc"));
    }
}

#[tokio::test]
async fn trainings_that_fit_on_a_machine_together_do_not_wait() {
    let laptop = Machine::named("laptop").start().await;
    let half = Job { limits: "cpus = 2", ..ENDLESS };
    let jobs = [(); 3].map(|()| laptop.start_job(half));
    // Nobody knows which of them is ready first.
    let split = || jobs.iter().partition(|job| has_said(job, "on laptop: started"));
    let is_waiting = |job: &Arc<jobs::Job>| has_said(job, "which comes first on laptop");
    wait_until("one to wait for the others", || {
        let (running, waiting): (Vec<_>, Vec<_>) = split();
        running.len() == 2 && is_waiting(waiting[0])
    })
    .await;
    let (running, waiting): (Vec<_>, Vec<_>) = split();
    running[0].cancel();
    wait_until("it to start", || has_said(waiting[0], "on laptop: started")).await;
}

#[tokio::test]
async fn a_training_goes_to_a_free_machine_even_if_it_would_fit_next_to_another() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine { kind: "pc", ..Machine::named("pc") }.start().await;
    introduce(&laptop, &pc).await;
    let half = Job { limits: "cpus = 2", ..ENDLESS };
    let first = laptop.start_job(half);
    wait_until("the first one to start", || has_said(&first, "on laptop: started")).await;
    let second = laptop.start_job(half);
    wait_until("the second one to start", || has_said(&second, "on pc: started")).await;
}

#[tokio::test]
async fn a_training_moves_to_a_much_faster_machine_that_arrives() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::fast("pc").start().await;
    let long = TRAINING.work.replace("rounds = 5", "rounds = 40");
    let job = laptop.start_job(Job { work: &long, ..TRAINING });
    wait_until("the first round", || done_so_far(&job) > 0).await;
    introduce(&laptop, &pc).await;

    let job = laptop.wait_for(job.number).await.unwrap();
    let news = "moving from laptop to pc, where the rest takes less than half the time";
    assert_eq!(job.times_shown(news), 1, "{:?}", job.lines);
    let (before, after) = (job.units_started_on("laptop"), job.units_started_on("pc"));
    assert_eq!(before + after, 40, "it moves between two rounds");
    assert!(after > 20, "it stays on the laptop for {before} rounds");
}

/// The pc says that it is four times faster, but it is slower.
#[tokio::test]
async fn a_training_comes_back_from_a_machine_that_has_disappointed_it() {
    let laptop = Machine::named("laptop").start().await;
    let behaviour = Behaviour::ExaggeratesItsSpeed;
    let pc = Machine { speed: 800.0, behaviour, kind: "pc", ..Machine::named("pc") };
    let pc = pc.start().await;
    let work = TRAINING.work.replace("rounds = 5", "rounds = 40");
    let job = laptop.start_job(Job { run: r#"["train", "100"]"#, work: &work, ..TRAINING });
    wait_until("the first round", || done_so_far(&job) > 0).await;
    introduce(&laptop, &pc).await;

    let job = laptop.wait_for(job.number).await.unwrap();
    assert!(job.has_shown("moving from pc to laptop"), "{:?}", job.lines);
    assert_eq!(job.units_started_on("pc"), 1, "{:?}", job.lines);
}

/// Here too the pc is slower than it says. The laptop has already done the same
/// training, and nobody has to find out again which of them is better.
#[tokio::test]
async fn a_training_that_is_sent_again_goes_at_once_where_it_was_faster() {
    let laptop = Machine::named("laptop").start().await;
    let behaviour = Behaviour::ExaggeratesItsSpeed;
    let pc = Machine { speed: 800.0, behaviour, kind: "pc", ..Machine::named("pc") };
    let pc = pc.start().await;
    introduce(&laptop, &pc).await;
    let manifest = laptop.write_manifest(Job { run: r#"["train", "100"]"#, ..TRAINING });
    for name in ["pc", "laptop"] {
        let job = laptop.start_from_on(&[name], &manifest).await;
        assert_eq!(laptop.wait_for(job.number).await.unwrap().units_started_on(name), 5);
    }
    for _ in 0..2 {
        let job = laptop.start_from(&manifest).unwrap();
        let job = laptop.wait_for(job.number).await.unwrap();
        assert_eq!(job.units_started_on("laptop"), 5, "{:?}", job.lines);
    }
}

/// Its script takes a third of a second to the pc, and its state two seconds every time.
#[tokio::test]
async fn a_training_that_is_sent_again_knows_how_much_has_to_travel() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::fast("pc").start().await;
    introduce(&laptop, &pc).await;
    let manifest = laptop.write_manifest(TRAINING);
    let traffic = laptop.node.network.traffic_with(pc.node.id);
    let (fast, slow) = (Some(1 << 30), Some(100));
    for (sending, receiving, name) in
        [(fast, fast, "pc"), (slow, fast, "laptop"), (fast, slow, "laptop")]
    {
        traffic.learn(Line { sending, receiving });
        let job = laptop.start_from(&manifest).unwrap();
        let job = laptop.wait_for(job.number).await.unwrap();
        assert_eq!(job.units_started_on(name), 5, "{:?}", job.lines);
    }
}

/// A long training with a file of a million bytes.
fn start_with_a_large_file(laptop: &SimulatedNode, steps: u32) -> Arc<jobs::Job> {
    let run = format!(r#"["train", "{steps}"]"#);
    let work = TRAINING.work.replace("rounds = 5", "rounds = 20");
    let manifest = laptop.write_manifest(Job { run: &run, work: &work, ..TRAINING });
    fs::write(manifest.with_file_name("code").join("words"), vec![7; 1_000_000]).unwrap();
    laptop.start_from(&manifest).unwrap()
}

/// The pc would do all of it in a tenth of a second, and the laptop needs two.
#[tokio::test]
async fn a_training_does_not_move_if_its_files_take_longer_than_the_rest() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::fast("pc").start().await;
    let job = start_with_a_large_file(&laptop, 200);
    wait_until("most of the rounds", || done_so_far(&job) >= 14).await;
    // Its file would travel for half a second.
    let line = Line { sending: Some(2_000_000), receiving: None };
    laptop.node.network.traffic_with(pc.node.id).learn(line);
    introduce(&laptop, &pc).await;
    let job = laptop.wait_for(job.number).await.unwrap();
    assert_eq!(job.units_started_on("laptop"), 20, "{:?}", job.lines);
}

#[tokio::test]
async fn a_training_stays_where_its_files_already_are() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::fast("pc").start().await;
    introduce(&laptop, &pc).await;
    // It takes two seconds on the pc, and forty on the laptop.
    let job = start_with_a_large_file(&laptop, 4000);
    wait_until("the first round", || done_so_far(&job) > 0).await;
    let line = Line { sending: Some(10_000), receiving: None };
    laptop.node.network.traffic_with(pc.node.id).learn(line);
    let job = laptop.wait_for(job.number).await.unwrap();
    assert_eq!(job.units_started_on("pc"), 20, "{:?}", job.lines);
}

/// What travels in every round counts in every round.
#[tokio::test]
async fn a_training_comes_back_if_its_state_travels_too_slowly() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::fast("pc").start().await;
    introduce(&laptop, &pc).await;
    // Each round takes a tenth of a second on the pc, and two seconds here.
    let work = TRAINING.work.replace("rounds = 5", "rounds = 1000");
    let training = Job { run: r#"["train", "4000"]"#, work: &work, ..TRAINING };
    let traffic = laptop.node.network.traffic_with(pc.node.id);
    let (fast, very_slow) = (Some(1 << 30), Some(10));
    for (sending, receiving) in [(very_slow, fast), (fast, very_slow)] {
        traffic.learn(Line { sending: fast, receiving: fast });
        let job = laptop.start_job(training);
        wait_until("the first round", || done_so_far(&job) > 0).await;
        traffic.learn(Line { sending, receiving });
        wait_until("it to come back", || has_said(&job, "moving from pc to laptop")).await;
        job.cancel();
    }
}

/// What is done stays done, and the one that waits for the same machine moves too.
#[tokio::test]
async fn a_training_goes_on_elsewhere_when_its_machine_leaves() {
    let laptop = Machine::named("laptop").start().await;
    let pc =
        Machine { longest_silence: Duration::from_secs(1), ..Machine::fast("pc") }.start().await;
    introduce(&laptop, &pc).await;

    let training = Job { run: r#"["train", "8000"]"#, ..TRAINING };
    let by_hand = laptop.start_job_on(&["pc"], training).await;
    let [first, second] = [(); 2].map(|()| laptop.start_job(TRAINING));
    wait_until("the second to wait", || waits_for(&second, &first, "pc")).await;
    wait_until("the first round", || done_so_far(&by_hand) > 0).await;
    pc.pull_the_plug();

    let jobs = wait_for_all(&laptop, &[first, second.clone()]).await;
    assert!(jobs.iter().all(|job| job.units_started_on("laptop") == 5), "{:?}", jobs[0].lines);
    let is_waiting = || has_said(&by_hand, "waiting for pc: this job runs only there");
    wait_until("the one that our owner has sent there to wait", is_waiting).await;
    assert!(!has_said(&by_hand, "on laptop"));
}

#[tokio::test]
async fn a_training_that_loses_its_machine_goes_on_from_its_last_round() {
    let laptop = Machine::named("laptop").start().await;
    let pc =
        Machine { longest_silence: Duration::from_secs(1), ..Machine::fast("pc") }.start().await;
    introduce(&laptop, &pc).await;

    // It takes a second on the laptop, and a twentieth of it on the pc.
    let long = TRAINING.work.replace("rounds = 5", "rounds = 20");
    let job = laptop.start_job(Job { run: r#"["train", "2000"]"#, work: &long, ..TRAINING });
    wait_until("most of the rounds", || done_so_far(&job) >= 17).await;
    pc.pull_the_plug();
    let job = laptop.wait_for(job.number).await.unwrap();
    assert!(job.units_started_on("laptop") <= 3, "{:?}", job.lines);
    assert!(job.has_shown("round 19, unit 0 on"), "{:?}", job.lines);
}

/// The pc is faster, but nobody knows for how long its owner needs it.
#[tokio::test]
async fn a_training_does_not_wait_for_a_machine_that_its_owner_is_using() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::fast("pc").start().await;
    introduce(&laptop, &pc).await;
    let endless = Job { run: r#"["train", "100000000"]"#, ..TRAINING };
    let of_the_owner = pc.start_job(endless);
    wait_until("the pc to be busy", || has_said(&of_the_owner, "on pc: started")).await;

    let job = laptop.submit(TRAINING).await.unwrap();
    assert_eq!(job.units_started_on("laptop"), 5, "{:?}", job.lines);
}

/// The pc works for the tablet half of the time, so it is worth as much as a machine
/// of half its speed.
#[tokio::test]
async fn a_machine_that_others_use_counts_only_for_our_part() {
    let pc = Machine { speed: 3000.0, kind: "pc", ..Machine::named("pc") }.start().await;
    let tablet = Machine { cpus: 1, ..Machine::named("tablet") }.start().await;
    let laptop = Machine::named("laptop").start().await;
    introduce(&pc, &tablet).await;
    introduce(&pc, &laptop).await;

    assert_eq!(laptop.submit(TRAINING).await.unwrap().units_started_on("pc"), 5);
    let of_the_tablet = tablet.start_job_on(&["pc"], ENDLESS).await;
    wait_until("the pc to be busy", || has_said(&of_the_tablet, "on pc: started")).await;
    assert_eq!(laptop.submit(TRAINING).await.unwrap().units_started_on("laptop"), 5);
}

#[tokio::test]
async fn a_machine_with_an_old_version_is_used_only_if_nobody_else_can() {
    let laptop = Machine::named("laptop").start().await;
    let (_us, connection) = connect_to(&laptop).await;
    say(&connection, OLD_VERSION).await;
    wait_until("the connection", || !laptop.node.network.connected().is_empty()).await;
    let job = laptop.submit(TRAINING).await.unwrap();
    assert_eq!(job.units_started_on("laptop"), 5, "{:?}", job.lines);

    let job = laptop.start_job(Job { limits: "cpus = 16", ..TRAINING });
    let mut question = wait_to_be_asked(&connection).await;
    question.say(&your_turn(1000.0)).await.unwrap();
    assert!(matches!(question.hear().await.unwrap(), Message::Run(_)));
    assert!(has_said(&job, "not using laptop: it lends 4 CPUs, but the job needs 16"));
}

/// Keeps the laptop busy with short rounds, so that others could come in between.
async fn keep_busy(laptop: &SimulatedNode) -> Arc<jobs::Job> {
    let work = TRAINING.work.replace("rounds = 5", "rounds = 1000");
    let training = Job { run: r#"["train", "50"]"#, work: &work, ..TRAINING };
    laptop.start_job_on(&["laptop"], training).await
}

/// A newcomer is always checked, but not by a machine that has something better to
/// do.
#[tokio::test]
async fn whoever_has_a_training_to_do_gives_no_second_opinions() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;

    let ours = keep_busy(&laptop).await;
    let long = TRAINING.work.replace("rounds = 5", "rounds = 100");
    let on_the_pc = laptop.start_job(Job { work: &long, ..TRAINING });
    wait_until("some rounds", || done_so_far(&on_the_pc) > 3).await;
    assert!(!has_said(&on_the_pc, "repeating it"));
    ours.cancel();
    let is_repeating = || has_said(&on_the_pc, "on laptop: repeating it");
    wait_until("the laptop to repeat what the pc does", is_repeating).await;
}

#[tokio::test]
async fn a_dispute_is_settled_even_by_whoever_has_a_training_to_do() {
    let laptop = Machine::named("laptop").start().await;
    let behaviour = Behaviour::DoesHalfTheWork;
    let cheater = Machine { behaviour, speed: 8000.0, ..Machine::named("cheater") }.start().await;
    let tablet = Machine::named("tablet").start().await;
    introduce(&laptop, &cheater).await;
    introduce(&laptop, &tablet).await;

    let _ours = keep_busy(&laptop).await;
    let job = laptop.submit(TRAINING).await.unwrap();
    assert!(job.has_shown("cheater gave a wrong result"), "{:?}", job.lines);
    assert!(job.has_shown("on laptop: repeating it"), "{:?}", job.lines);
}

/// The laptop is slower, so it has not yet finished when the round is over.
#[tokio::test]
async fn whoever_repeats_a_round_does_not_get_the_next_one() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine { speed: 3000.0, ..Machine::named("pc") }.start().await;
    introduce(&laptop, &pc).await;
    let job = laptop.submit(TRAINING).await.unwrap();
    assert!(job.has_shown("on laptop: repeating it"), "{:?}", job.lines);
    assert_eq!(job.units_started_on("pc"), 5, "{:?}", job.lines);
}

/// The pc says that it is fast, but it does not finish in time.
#[tokio::test]
async fn a_round_that_goes_wrong_on_a_machine_is_done_elsewhere() {
    let laptop = Machine::named("laptop").start().await;
    let behaviour = Behaviour::ExaggeratesItsSpeed;
    let pc = Machine { speed: 1000.0, behaviour, kind: "pc", ..Machine::named("pc") };
    let pc = pc.start().await;
    introduce(&laptop, &pc).await;

    let training =
        Job { run: r#"["train", "1500"]"#, limits: "cpus = 4\ntimeout = \"1s\"", ..TRAINING };
    let job = laptop.submit(training).await.unwrap();
    assert_eq!(job.units_started_on("laptop"), 5, "{:?}", job.lines);
    // It gets a second chance, and then a rest.
    assert_eq!(job.units_started_on("pc"), 2, "{:?}", job.lines);
    assert!(job.has_shown("not using pc: it failed 2 times in a row"), "{:?}", job.lines);
}

#[tokio::test]
async fn a_training_that_is_cancelled_lets_the_next_one_go() {
    let laptop = Machine::named("laptop").start().await;
    let [first, second, third] = [(); 3].map(|()| laptop.start_job(ENDLESS));
    wait_until("the third to wait", || waits_for(&third, &second, "laptop")).await;
    second.cancel();
    wait_until("the third to come next", || waits_for(&third, &first, "laptop")).await;
    first.cancel();
    wait_until("the third to start", || has_said(&third, "on laptop: started")).await;
}

#[tokio::test]
async fn a_training_that_waits_goes_to_a_machine_that_arrives() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine { kind: "pc", ..Machine::named("pc") }.start().await;
    let [first, second] = [(); 2].map(|()| laptop.start_job(ENDLESS));
    wait_until("the second to wait", || waits_for(&second, &first, "laptop")).await;
    introduce(&laptop, &pc).await;
    wait_until("the second to start", || has_said(&second, "on pc: started")).await;
}

/// The first has much more to read before it can start.
#[tokio::test]
async fn trainings_go_in_the_order_in_which_they_were_sent() {
    let laptop = Machine::named("laptop").start().await;
    let manifest = laptop.write_manifest(TRAINING);
    fs::write(manifest.with_file_name("code").join("words"), vec![7; 30 << 20]).unwrap();
    let first = laptop.start_from(&manifest).unwrap();
    let second = laptop.start_job(TRAINING);
    wait_until("the second to start", || has_said(&second, "on laptop: started")).await;
    assert_eq!(done_so_far(&first), 5);
}

#[tokio::test]
async fn after_a_restart_trainings_go_on_in_the_same_order() {
    let laptop = Machine::named("laptop").start().await;
    let long = TRAINING.work.replace("rounds = 5", "rounds = 10");
    let [first, second] =
        [(); 2].map(|()| laptop.start_job(Job { work: &long, ..TRAINING }).number);
    let first_job = laptop.node.jobs.find(first).unwrap();
    wait_until("the first rounds", || done_so_far(&first_job) > 1).await;

    let laptop = laptop.crash_and_start_again().await;
    let [first, second] = [first, second].map(|number| laptop.node.jobs.find(number).unwrap());
    wait_until("the second to start", || has_said(&second, "on laptop: started")).await;
    assert_eq!(done_so_far(&first), 10);
    assert!(has_said(&first, "going on: "));
}

/// The first asks a machine that does not answer, and the second does not.
#[tokio::test]
async fn a_training_waits_a_moment_for_the_choice_of_an_earlier_one() {
    let laptop = Machine::named("laptop").start().await;
    let (_us, connection) = connect_to(&laptop).await;
    say(&connection, br#"{"name": "friend", "lent_for": null, "revision": 1}"#).await;
    wait_until("the connection", || !laptop.node.network.connected().is_empty()).await;

    let first = laptop.start_job(ENDLESS);
    let second = laptop.start_job_on(&["laptop"], ENDLESS).await;
    wait_until("the second to wait", || waits_for(&second, &first, "laptop")).await;
    let times = |job: &jobs::Job| {
        let report = job.progress.report();
        report.lines.iter().filter(|line| line.starts_with("waiting for")).count()
    };
    assert_eq!((times(&first), times(&second)), (0, 1), "{:?}", second.progress.report().lines);
}

#[tokio::test]
async fn a_machine_that_offers_nonsense_is_not_used() {
    let laptop = Machine::named("laptop").start().await;
    let (_us, connection) = connect_to(&laptop).await;
    say(&connection, br#"{"name": "friend", "lent_for": null, "revision": 1}"#).await;
    wait_until("the connection", || !laptop.node.network.connected().is_empty()).await;

    let job = laptop.start_job(ENDLESS);
    let machine = MachineInfo { device: Device::Cpu, kind: "pc".into(), speed: 40_000.0 };
    let offer = Offer { machine, share: 1e9, cpus: 4, memory: Size::gigabytes(8) };
    for _ in 0..2 {
        let is_this = |message: &Message| matches!(message, Message::AskForOffer(_));
        let mut question = wait_for_question(&connection, is_this).await;
        question.say(&Message::Offer(offer.clone())).await.unwrap();
    }
    wait_until("it to start", || has_said(&job, "on laptop: started")).await;
    assert!(has_said(&job, "not using friend: it failed 2 times in a row"));
}

/// The first round is not longer only because the job had to wait before it.
#[tokio::test]
async fn the_time_spent_in_line_says_nothing_about_the_end() {
    let laptop = Machine::named("laptop").start().await;
    let first = laptop.start_job(Job { run: r#"["train", "1600"]"#, ..TRAINING });
    let long = TRAINING.work.replace("rounds = 5", "rounds = 20");
    let second = laptop.start_job(Job { work: &long, ..TRAINING });
    wait_until("the second to wait", || waits_for(&second, &first, "laptop")).await;
    let expected_end = || second.progress.report().expected_end;
    wait_until("the first round", || expected_end().is_some()).await;
    // Each round takes a fifth of a second, after a wait of four seconds.
    let time_left = expected_end().unwrap().saturating_duration_since(Instant::now());
    assert!(time_left < Duration::from_secs(20), "{time_left:?}");
}
