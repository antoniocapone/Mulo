//! What happens when an owner chooses other machines for a job that is not over.

use std::collections::BTreeSet;
use std::fs;
use std::time::Duration;

use mulo::commands::Request;
use mulo::jobs;
use mulo::machine::Device;
use mulo::net::protocol::Message;
use mulo::offers::Offer;
use mulo::quantity::Size;
use mulo::runner::MachineInfo;
use mulo::team::Team;

use crate::names::{OLD_VERSION, connect_to, say};
use crate::notices::{wait_for_question, wait_to_be_asked};
use crate::simulation::{
    Job, Machine, SimulatedNode, done_so_far, has_said, introduce, wait_until,
};

/// Each round takes a second on a common machine.
const TRAINING: Job = Job {
    run: r#"["train", "2000"]"#,
    work: "kind = \"rounds\"\nrounds = 5\nunits = 1\nstate = \"state.safetensors\"",
    limits: "cpus = 4",
    verify: "",
};
/// Its first round never ends.
const ENDLESS: Job = Job { run: r#"["train", "100000000"]"#, ..TRAINING };

const STOPPED: &str = "stopped, because you want this job elsewhere";

/// Lets only these machines work on a job from now on, or all if there are none. Returns
/// what the terminal shows.
async fn move_to(
    laptop: &SimulatedNode,
    machines: &[&str],
    job: &jobs::Job,
) -> Result<String, String> {
    let on = machines.iter().map(ToString::to_string).collect();
    laptop.command(Request::Move { job: job.number, on, start_again: false }).await
}

#[tokio::test]
async fn a_training_that_is_moved_goes_on_from_its_last_round_with_the_same_files() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::fast("pc").start().await;
    introduce(&laptop, &pc).await;
    let manifest = laptop.write_manifest(TRAINING);
    let job = laptop.start_from_on(&["laptop"], &manifest).await;
    let has_begun = || has_said(&job, "round 1, unit 0 on laptop: started");
    wait_until("the second round", has_begun).await;
    // Its owner is already writing other scripts there.
    fs::remove_dir_all(manifest.with_file_name("code")).unwrap();
    let answer = move_to(&laptop, &["pc"], &job).await.unwrap();
    let begins_again = "What was running on laptop begins again on pc, with the same files.";
    assert_eq!(answer, format!("Job 1 runs only on pc from now on.\n{begins_again}"));

    let finished = laptop.wait_for(job.number).await.unwrap();
    let lines = &finished.lines;
    assert!(finished.has_shown(&format!("round 1, unit 0 on laptop: {STOPPED}")), "{lines:?}");
    let started = ["laptop", "pc"].map(|name| finished.units_started_on(name));
    assert_eq!(started, [2, 4], "{lines:?}");
    let remembered = laptop.node.jobs.diary.job(job.number).unwrap();
    assert_eq!(remembered.only_on(), BTreeSet::from([pc.node.id]));
}

#[tokio::test]
async fn a_training_stays_where_it_is_if_it_would_have_to_wait_elsewhere() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::fast("pc").start().await;
    let (tablet, mac) =
        (Machine::named("tablet").start().await, Machine::named("mac").start().await);
    introduce(&laptop, &pc).await;
    introduce(&laptop, &mac).await;
    laptop.trust(&tablet);
    let on_the_pc = laptop.start_job_on(&["pc"], ENDLESS).await;
    wait_until("the pc to be busy", || has_said(&on_the_pc, "on pc: started")).await;
    let of_its_owner = mac.start_job_on(&["mac"], ENDLESS).await;
    wait_until("the mac to be busy", || has_said(&of_its_owner, "on mac: started")).await;
    let job = laptop.start_job_on(&["laptop"], ENDLESS).await;
    wait_until("it to start", || has_said(&job, "on laptop: started")).await;

    let not_trusted = "it does not trust this node yet";
    let its_owner = "busy with the jobs of its owner.";
    for (machine, reason) in [("pc", "after job 1, "), ("mac", its_owner), ("tablet", not_trusted)]
    {
        let error = move_to(&laptop, &[machine], &job).await.unwrap_err();
        let reason = format!("because elsewhere it would have to wait. {machine}: {reason}");
        assert!(error.starts_with(&format!("job 2 stays on laptop, {reason}")), "{error}");
        let advice = "run \"mulo cancel 2\" and then \"mulo resume 2 --on MACHINE\"";
        assert!(error.ends_with(advice), "{error}");
    }
    let shown = laptop.command(Request::ShowJobs).await.unwrap();
    assert!(shown.contains("0 of 5 rounds done, now on laptop"), "{shown}");
    assert!(!has_said(&job, STOPPED) && job.only_on() == BTreeSet::from([laptop.node.id]));

    on_the_pc.cancel();
    on_the_pc.progress.wait_for_the_end().await;
    // It is enough that one of them has time.
    move_to(&laptop, &["pc", "tablet"], &job).await.unwrap();
    wait_until("it to start there", || has_said(&job, "on pc: started")).await;
}

/// Its rounds are so short that it often is between one and the next.
#[tokio::test]
async fn a_training_stays_where_it_is_also_between_two_rounds() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::fast("pc").start().await;
    introduce(&laptop, &pc).await;
    let on_the_pc = laptop.start_job_on(&["pc"], ENDLESS).await;
    wait_until("the pc to be busy", || has_said(&on_the_pc, "on pc: started")).await;
    let work = TRAINING.work.replace("rounds = 5", "rounds = 10000");
    let short = Job { run: r#"["train", "10"]"#, work: &work, ..TRAINING };
    let job = laptop.start_job_on(&["laptop"], short).await;
    wait_until("the first round", || done_so_far(&job) >= 1).await;
    for _ in 0..30 {
        let error = move_to(&laptop, &["pc"], &job).await.unwrap_err();
        assert!(error.starts_with("job 2 stays on laptop"), "{error}");
    }
}

/// It loses nothing, so it may go wherever its owner wants.
#[tokio::test]
async fn a_training_that_only_waits_can_be_sent_to_wait_elsewhere() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::fast("pc").start().await;
    let (tablet, mac) =
        (Machine::named("tablet").start().await, Machine::named("mac").start().await);
    introduce(&laptop, &pc).await;
    laptop.trust(&tablet);
    laptop.trust(&mac);
    let first = laptop.start_job_on(&["laptop"], ENDLESS).await;
    let job = laptop.start_job_on(&["laptop"], ENDLESS).await;
    let is_second = || job.describe() == format!("waiting for job {}", first.number);
    wait_until("it to wait for the first", is_second).await;

    for name in ["tablet", "mac"] {
        let answer = move_to(&laptop, &[name], &job).await.unwrap();
        assert_eq!(answer, format!("Job 2 runs only on {name} from now on."));
        let is_waiting =
            || has_said(&job, &format!("waiting for {name}: this job runs only there"));
        wait_until("it to wait there", is_waiting).await;
        assert_eq!(job.describe(), "0 of 5 rounds done");
    }

    let answer = move_to(&laptop, &[], &job).await.unwrap();
    assert_eq!(answer, "Job 2 may run on any machine from now on.");
    wait_until("it to start", || has_said(&job, "on pc: started")).await;
}

#[tokio::test]
async fn a_single_unit_begins_again_only_if_its_owner_agrees() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::fast("pc").start().await;
    introduce(&laptop, &pc).await;
    let unit = Job { work: "kind = \"map\"\nunits = 1", ..ENDLESS };
    let job = laptop.start_job_on(&["laptop"], unit).await;
    wait_until("it to start", || has_said(&job, "on laptop: started")).await;

    let error = move_to(&laptop, &["pc"], &job).await.unwrap_err();
    let advice = "it would have to begin again from nothing. To agree to this, add \
                  \"--start-again\"";
    assert!(error.ends_with(advice), "{error}");
    assert!(!has_said(&job, STOPPED));
    let request = Request::Move { job: job.number, on: vec!["pc".into()], start_again: true };
    laptop.command(request).await.unwrap();
    wait_until("it to start there", || has_said(&job, "on pc: started")).await;
}

/// Only a job with a single unit has nothing to keep.
#[tokio::test]
async fn units_that_are_independent_move_without_another_question() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::fast("pc").start().await;
    introduce(&laptop, &pc).await;
    let on_the_pc = laptop.start_job_on(&["pc"], ENDLESS).await;
    wait_until("the pc to be busy", || has_said(&on_the_pc, "on pc: started")).await;
    let units = Job { work: "kind = \"map\"\nunits = 2", ..TRAINING };
    let job = laptop.start_job_on(&["laptop"], units).await;
    wait_until("the first unit to start", || !job.runs_on().is_empty()).await;
    // There they take turns with the training.
    move_to(&laptop, &["pc"], &job).await.unwrap();
    on_the_pc.cancel();
    let job = laptop.wait_for(job.number).await.unwrap();
    assert_eq!(job.units_started_on("pc"), 2, "{:?}", job.lines);
}

/// It does not say whether it is busy, so our owner has to know.
#[tokio::test]
async fn a_training_can_move_to_a_machine_with_an_old_version() {
    let laptop = Machine::named("laptop").start().await;
    let (_us, connection) = connect_to(&laptop).await;
    say(&connection, OLD_VERSION).await;
    let is_known = || laptop.node.network.connected().first().copied();
    wait_until("the connection", || is_known().is_some()).await;
    let name = laptop.node.name_of(is_known().unwrap());
    let job = laptop.start_job_on(&["laptop"], ENDLESS).await;
    wait_until("it to start", || has_said(&job, "on laptop: started")).await;
    move_to(&laptop, &[&name], &job).await.unwrap();
    wait_to_be_asked(&connection).await;
    assert!(has_said(&job, STOPPED));
}

/// Each of the three machines has one unit, for a second.
#[tokio::test]
async fn units_on_machines_that_may_stay_are_not_disturbed() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine { kind: "pc", ..Machine::named("pc") }.start().await;
    let tablet = Machine { kind: "tablet", ..Machine::named("tablet") }.start().await;
    introduce(&laptop, &pc).await;
    introduce(&laptop, &tablet).await;
    let job = laptop.start_job(Job { work: "kind = \"map\"\nunits = 3", ..TRAINING });
    let has_begun = |name: &str| has_said(&job, &format!("on {name}: started"));
    let all_have_begun = || ["laptop", "pc", "tablet"].into_iter().all(has_begun);
    wait_until("all of them to start", all_have_begun).await;

    // Nobody knows the pc, so its unit was going to be compared with that of another.
    move_to(&laptop, &["laptop", "tablet"], &job).await.unwrap();
    let job = laptop.wait_for(job.number).await.unwrap();
    assert_eq!(job.units_started_on("pc"), 1, "{:?}", job.lines);
    let elsewhere = job.units_started_on("laptop") + job.units_started_on("tablet");
    assert_eq!((elsewhere, job.times_shown(STOPPED)), (3, 1), "{:?}", job.lines);
}

/// A turn that a machine has already given us is of no use any more.
#[tokio::test]
async fn a_machine_that_is_left_out_gets_nothing_more() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::fast("pc").start().await;
    introduce(&laptop, &pc).await;
    let job = laptop.start_job(ENDLESS);
    let team = Team::new(laptop.node.clone(), job.clone());
    let is_welcome = || [&laptop, &pc].map(|machine| team.is_welcome(machine.node.id));
    assert_eq!(is_welcome(), [true, true]);
    move_to(&laptop, &["pc"], &job).await.unwrap();
    assert_eq!(is_welcome(), [false, true]);
}

/// The friend is faster than the laptop, but it takes a moment to say so.
#[tokio::test]
async fn a_training_that_has_waited_for_long_goes_to_the_best_of_its_new_machines() {
    let laptop = Machine::named("laptop").start().await;
    let tablet = Machine::named("tablet").start().await;
    laptop.trust(&tablet);
    let (_us, connection) = connect_to(&laptop).await;
    say(&connection, br#"{"name": "friend", "lent_for": null, "revision": 1}"#).await;
    wait_until("the connection", || !laptop.node.network.connected().is_empty()).await;
    let job = laptop.start_job_on(&["tablet"], ENDLESS).await;
    wait_until("it to wait", || has_said(&job, "waiting for tablet")).await;
    // At the beginning of a round, machines have three seconds to say what they offer.
    tokio::time::sleep(Duration::from_secs(4)).await;

    move_to(&laptop, &["laptop", "friend"], &job).await.unwrap();
    let is_this = |message: &Message| matches!(message, Message::AskForOffer(_));
    let mut question = wait_for_question(&connection, is_this).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let machine = MachineInfo { device: Device::Cpu, kind: "pc".into(), speed: 40_000.0 };
    let offer = Offer { machine, share: 1.0, cpus: 4, memory: Size::gigabytes(8) };
    question.say(&Message::Offer(offer)).await.unwrap();
    wait_to_be_asked(&connection).await;
    assert!(!has_said(&job, "on laptop: started"));
}

/// On the laptop a round takes twenty times longer than on the pc.
#[tokio::test]
async fn how_long_the_rounds_took_before_a_move_says_nothing_about_the_end() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::fast("pc").start().await;
    introduce(&laptop, &pc).await;
    let long = TRAINING.work.replace("rounds = 5", "rounds = 1000");
    let job = laptop.start_job_on(&["pc"], Job { work: &long, ..TRAINING }).await;
    wait_until("some rounds", || done_so_far(&job) > 2).await;
    move_to(&laptop, &["laptop"], &job).await.unwrap();
    wait_until("nobody to know when it ends", || job.time_left().is_none()).await;
    wait_until("the first round there", || job.time_left().is_some()).await;
    // Of seconds there is one for each round.
    let time_left = job.time_left().unwrap();
    assert!(time_left.ends_with(" minutes"), "{time_left}");
}

#[tokio::test]
async fn a_training_that_may_run_anywhere_again_goes_to_the_best_machine() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::fast("pc").start().await;
    introduce(&laptop, &pc).await;
    let job = laptop.start_job_on(&["laptop"], TRAINING).await;
    wait_until("the first round", || done_so_far(&job) > 0).await;
    let answer = move_to(&laptop, &[], &job).await.unwrap();
    assert_eq!(answer, "Job 1 may run on any machine from now on.", "nothing has to stop");
    let job = laptop.wait_for(job.number).await.unwrap();
    assert!(job.has_shown("moving from laptop to pc"), "{:?}", job.lines);
    let started = job.units_started_on("laptop") + job.units_started_on("pc");
    assert_eq!((started, job.times_shown(STOPPED)), (5, 0), "{:?}", job.lines);
}

/// As long as only one machine may run a unit, nobody can repeat it.
#[tokio::test]
async fn others_check_a_job_that_may_run_anywhere_again() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;
    let units = Job { run: r#"["train", "100"]"#, work: "kind = \"map\"\nunits = 40", ..TRAINING };
    let job = laptop.start_job_on(&["pc"], units).await;
    wait_until("some units", || done_so_far(&job) > 2).await;
    assert!(!has_said(&job, "on laptop:"));
    move_to(&laptop, &[], &job).await.unwrap();
    let job = laptop.wait_for(job.number).await.unwrap();
    assert!(job.has_shown("on laptop: repeating it"), "{:?}", job.lines);
}

#[tokio::test]
async fn a_job_that_has_ended_is_resumed_and_not_moved() {
    let laptop = Machine::named("laptop").start().await;
    let job = laptop.start_job(ENDLESS);
    job.cancel();
    job.progress.wait_for_the_end().await;
    let error = move_to(&laptop, &["laptop"], &job).await.unwrap_err();
    let advice = "job 1 has already ended: cancelled. To go on with it elsewhere, run \"mulo \
                  resume 1 --on MACHINE\"";
    assert_eq!(error, advice);
}
