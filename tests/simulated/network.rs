//! What happens between machines that trust each other, or do not.

use std::fs;
use std::time::Duration;

use mulo::commands::{Request, answer};
use mulo::net::{Problem, fingerprint};
use mulo::quantity::Size;
use mulo::settings::Changes;
use mulo::status::{self, PeerState};

use crate::simulation::{Job, Machine, introduce, unit_with, wait_until};

/// Eight units of half a second each, on the machines used here.
const LONG_JOB: Job =
    Job { run: r#"["train", "1000"]"#, work: "kind = \"map\"\nunits = 8", limits: "", verify: "" };

#[tokio::test]
async fn machines_that_trust_each_other_share_the_units_of_a_job() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;

    let job = laptop.submit(LONG_JOB).await.unwrap();
    assert!(job.units_started_on("laptop") > 0 && job.units_started_on("pc") > 0);
    assert!(job.results.join("unit-7/state.safetensors").exists());
}

/// Not even two equal machines measure exactly the same speed.
#[tokio::test]
async fn machines_of_similar_speed_train_together() {
    let laptop = Machine { speed: 2000.0, ..Machine::named("laptop") }.start().await;
    let pc = Machine { speed: 1700.0, ..Machine::named("pc") }.start().await;
    introduce(&laptop, &pc).await;

    let one_unit_at_a_time = "cpus = 4";
    let training = Job {
        work: "kind = \"rounds\"\nrounds = 2\nunits = 2\nstate = \"state.safetensors\"",
        limits: one_unit_at_a_time,
        ..LONG_JOB
    };
    let job = laptop.submit(training).await.unwrap();
    assert_eq!((job.units_started_on("laptop"), job.units_started_on("pc")), (2, 2));
}

#[tokio::test]
async fn a_job_survives_a_machine_that_loses_power() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;

    let accident = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        pc.pull_the_plug();
    };
    let (job, ()) = tokio::join!(laptop.submit(LONG_JOB), accident);
    let job = job.unwrap();
    assert!(job.has_shown("pc failed to do unit"), "{:?}", job.lines);
    for unit in 0..8 {
        assert!(job.results.join(format!("unit-{unit}/state.safetensors")).exists());
    }
}

#[tokio::test]
async fn a_job_waits_until_a_machine_large_enough_arrives() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine { cpus: 16, ..Machine::named("pc") }.start().await;

    let arrival = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        introduce(&laptop, &pc).await;
    };
    let large = Job { limits: "cpus = 16", ..LONG_JOB };
    let (job, ()) = tokio::join!(laptop.submit(large), arrival);
    let job = job.unwrap();
    assert!(job.has_shown("not using laptop: it lends 4 CPUs, but the job needs 16"));
    assert!(job.has_shown("waiting for a node that can run this job"));
    assert_eq!((job.units_started_on("laptop"), job.units_started_on("pc")), (0, 8));
}

/// Otherwise the queue could be told one thing, and the container another.
#[tokio::test]
async fn a_unit_gets_no_more_of_a_machine_than_it_has_announced() {
    let pc = Machine::named("pc").start().await;
    let mut unit = unit_with(&[]);
    let announced = unit.needs.clone();
    assert_eq!(pc.run_for_a_stranger(&announced, &unit).await, Ok(()));

    unit.needs.limits.memory = Size::gigabytes(16);
    let error = pc.run_for_a_stranger(&announced, &unit).await.unwrap_err();
    assert!(error.contains("the unit is not the one announced"), "{error}");
}

#[tokio::test]
async fn a_machine_without_room_for_the_files_of_a_job_says_what_to_do() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;
    pc.node.share(&Changes { cache: Some(Size(1 << 20)), ..Default::default() }).unwrap();

    let manifest = laptop.write_manifest(Job { limits: "results = \"1MB\"", ..LONG_JOB });
    fs::write(manifest.parent().unwrap().join("code/large"), vec![0; 2 << 20]).unwrap();
    let job = laptop.start_from(&manifest).unwrap();
    let job = laptop.wait_for(job.number).await.unwrap();
    let reason = "it has room for 1MB of files, but the job needs 3MB: its owner can change this";
    assert!(job.has_shown(&format!("not using pc: {reason}")), "{:?}", job.lines);
    assert_eq!(job.units_started_on("pc"), 0);
}

#[tokio::test]
async fn cancelling_a_job_frees_the_machines_it_was_using() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine { cpus: 16, ..Machine::named("pc") }.start().await;
    introduce(&laptop, &pc).await;

    let endless = Job { run: r#"["train", "1000000"]"#, limits: "cpus = 16", ..LONG_JOB };
    let moment = Duration::from_millis(500);
    laptop.submit_for(moment, endless).await;

    let quick = Job { run: r#"["infer"]"#, limits: "cpus = 16", ..LONG_JOB };
    let job = tokio::time::timeout(moment, pc.submit(quick)).await;
    assert!(job.expect("the machine is still busy").is_ok());
}

#[tokio::test]
async fn trust_must_be_mutual() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    laptop.trust(&pc);

    let problem = || laptop.node.network.problem_with(pc.node.id);
    wait_until("the connection to be refused", || problem().is_some()).await;
    assert!(matches!(problem(), Some(Problem::NotTrusted)), "{:?}", problem());
    assert!(!laptop.is_connected_to(&pc) && !pc.is_connected_to(&laptop));

    let lines = answer(&laptop.node, Request::ShowPeers).await.unwrap();
    let advice = format!("run \"mulo trust {}\" there", fingerprint(laptop.node.id));
    assert!(lines[1].contains(&advice), "{lines:?}");
}

#[tokio::test]
async fn a_node_that_trusts_another_only_has_to_wait_for_its_answer() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    laptop.trust(&pc);
    wait_until("the laptop to ask", || !pc.node.network.asking.list().is_empty()).await;
    let peers = status::peers(&pc.node).unwrap();
    assert_eq!((peers.len(), &peers[0].state), (1, &PeerState::Asking));

    // The pc has never heard where the laptop is, and does not need to.
    let decision = Request::Trust { node: peers[0].fingerprint.clone(), address: None };
    answer(&pc.node, decision).await.unwrap();
    wait_until("the nodes to be connected", || pc.is_connected_to(&laptop)).await;
    assert_eq!(status::peers(&pc.node).unwrap()[0].state, PeerState::Connected);
}

#[tokio::test]
async fn a_node_that_is_no_longer_trusted_is_cut_off() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;

    pc.distrust(&laptop);
    let problem = || laptop.node.network.problem_with(pc.node.id);
    let is_cut_off = || !laptop.is_connected_to(&pc) && !pc.is_connected_to(&laptop);
    wait_until("the laptop to be cut off", || problem().is_some() && is_cut_off()).await;
}
