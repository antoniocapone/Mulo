//! Jobs that have to wait, and are tried on the machine of whoever sent them.

use std::time::Duration;

use chrono::Local;
use iroh::SecretKey;
use mulo::commands::{Request, Submission};
use tokio::time::sleep;

use crate::errands::{TRAINING, laptop_and_pc};
use crate::simulation::{
    Job, Machine, SimulatedNode, done_so_far, has_said, wait_to_hear, wait_until,
};

/// It would take a quarter of an hour, but may only take half a minute.
const LONG: Job =
    Job { run: r#"["measure", "2000000"]"#, limits: "cpus = 2\ntimeout = \"30s\"", ..TRAINING };
const WRONG: Job = Job { run: r#"["stumble", "0"]"#, ..TRAINING };
const WENT_WELL: &str = "it was tried on this machine, and went well";

/// A laptop that trusts a pc which is never there, so whatever has to go there waits.
async fn laptop_without_its_pc() -> SimulatedNode {
    let laptop = Machine::named("laptop").start_alone().await;
    let pc = SecretKey::generate().public();
    laptop.node.ledger.trust(pc, "pc", None).unwrap();
    laptop
}

#[tokio::test]
async fn a_mistake_is_known_before_the_turn_comes() {
    let (laptop, pc) = laptop_and_pc().await;
    let endless = Job { run: r#"["measure", "2000000"]"#, ..TRAINING };
    let first = laptop.start_job_on(&["pc"], endless).await;
    let second = laptop.start_job_on(&["pc"], WRONG).await;
    let error = laptop.wait_for(second.number).await.err().unwrap();
    assert!(error.contains("it was tried on this machine, and it has stumbled"), "{error}");
    assert!(!first.has_ended() && pc.units_begun() == 1, "its turn has come before");

    // Its owner may know better.
    laptop
        .command(Request::Resume { job: second.number, on: None, units: None, follow: false })
        .await
        .unwrap();
    sleep(Duration::from_secs(7)).await;
    let second = laptop.node.jobs.find(second.number).unwrap();
    assert!(!second.has_ended() && laptop.units_begun() == 1);
    first.cancel();
    second.cancel();
}

/// How long a script may take is for the real thing.
#[tokio::test(start_paused = true)]
async fn a_script_that_works_for_a_minute_keeps_its_place() {
    let laptop = laptop_without_its_pc().await;
    let job = laptop.start_job_on(&["pc"], LONG).await;
    wait_until("the rehearsal", || laptop.units_begun() == 1).await;
    sleep(Duration::from_secs(55)).await;
    assert!(!has_said(&job, WENT_WELL), "it was too short");
    wait_to_hear(&job, WENT_WELL).await;
    wait_until("the machine to be free", || laptop.node.queue.units().running == 0).await;
    assert!(!job.has_ended() && done_so_far(&job) == 0);
    sleep(Duration::from_secs(600)).await;
    assert_eq!(laptop.units_begun(), 1, "once is enough");
    job.cancel();
}

#[tokio::test]
async fn a_rehearsal_ends_as_soon_as_the_real_turn_comes() {
    let (laptop, pc) = laptop_and_pc().await;
    let first =
        laptop.start_job_on(&["pc"], Job { run: r#"["measure", "2500"]"#, ..TRAINING }).await;
    let second = laptop.start_job_on(&["pc"], LONG).await;
    wait_until("the rehearsal", || laptop.node.queue.units().running == 1).await;
    first.cancel();
    wait_until("the real turn", || pc.units_begun() > 1 && pc.node.queue.units().running == 1)
        .await;
    wait_until("the end of the rehearsal", || laptop.node.queue.units().running == 0).await;
    assert!(!has_said(&second, WENT_WELL) && !second.has_ended());
    second.cancel();
}

#[tokio::test(start_paused = true)]
async fn a_machine_that_needs_its_battery_tries_nothing() {
    let laptop = laptop_without_its_pc().await;
    laptop.node.queue.set_unplugged_at(Some(Local::now()));
    let job = laptop.start_job_on(&["pc"], LONG).await;
    sleep(Duration::from_secs(60)).await;
    assert_eq!(laptop.units_begun(), 0);
    laptop.node.queue.set_unplugged_at(None);
    sleep(Duration::from_secs(60)).await;
    wait_to_hear(&job, WENT_WELL).await;
    job.cancel();
}

#[tokio::test(start_paused = true)]
async fn what_this_machine_cannot_run_is_not_tried() {
    let laptop = laptop_without_its_pc().await;
    for limits in ["gpu = \"required\"", "cpus = 64"] {
        let job = laptop.start_job_on(&["pc"], Job { limits, ..WRONG }).await;
        sleep(Duration::from_secs(60)).await;
        assert!(!job.has_ended() && laptop.units_begun() == 0, "{limits}");
        job.cancel();
    }
}

/// Several trainings with the same scripts would all go wrong in the same way.
#[tokio::test(start_paused = true)]
async fn the_same_scripts_are_only_tried_once() {
    let laptop = laptop_without_its_pc().await;
    let first = laptop.start_job_on(&["pc"], LONG).await;
    let second = laptop.start_job_on(&["pc"], LONG).await;
    sleep(Duration::from_secs(120)).await;
    assert_eq!(laptop.units_begun(), 1);
    assert!([&first, &second].iter().any(|job| has_said(job, WENT_WELL)));
    [first, second].iter().for_each(|job| job.cancel());
}

/// Its settings make no difference to most mistakes.
#[tokio::test(start_paused = true)]
async fn of_several_attempts_only_one_is_tried() {
    let laptop = laptop_without_its_pc().await;
    let work = format!("{}\n[settings]\nsteps = 2000000", LONG.work);
    let manifest =
        laptop.write_manifest(Job { run: r#"["measure", "{steps}"]"#, work: &work, ..LONG });
    let (manifests, on) = (vec![manifest], vec!["pc".into()]);
    let tried = vec!["steps=2000000,3000000,4000000".into()];
    let submission = Submission { manifests, on, tried, ..Submission::default() };
    laptop.command(Request::Submit(submission)).await.unwrap();
    sleep(Duration::from_secs(200)).await;
    assert_eq!((laptop.node.jobs.list().len(), laptop.units_begun()), (3, 1));
    laptop.node.jobs.list().iter().for_each(|job| job.cancel());
}
