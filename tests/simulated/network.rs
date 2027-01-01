//! What happens between machines that trust each other, or do not.

use std::fs;
use std::time::Duration;

use iroh::endpoint::presets;
use iroh::{Endpoint, SecretKey};
use mulo::commands::{Request, answer};
use mulo::net::{Problem, fingerprint};
use mulo::quantity::{Alone, Size};
use mulo::settings::Changes;
use mulo::status::{self, PeerState};

use tokio::runtime::Runtime;
use tokio::time::Instant;

use crate::names::{INTRODUCTION, connect_again, connect_to, say};
use crate::notices::wait_to_be_asked;
use crate::simulation::{Job, Machine, has_said, introduce, unit_with, wait_until};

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

/// We may not have noticed, for example because this computer has slept.
#[tokio::test]
async fn a_machine_that_connects_again_had_lost_us() {
    let laptop = Machine::named("laptop").start().await;
    let network = &laptop.node.network;
    let before = Instant::now();
    let (us, _first) = connect_to(&laptop).await;
    wait_until("the first connection", || network.connected().contains(&us.id())).await;
    assert!(!network.was_lost_since(us.id(), before));
    let _second = connect_again(&us, &laptop).await;
    wait_until("the second one", || network.was_lost_since(us.id(), before)).await;
}

/// Every time it is back before we have noticed that it was gone, and our question is lost.
#[tokio::test]
async fn a_machine_that_loses_a_question_is_asked_again_at_once() {
    let laptop = Machine::doomed("laptop").start().await;
    let key = SecretKey::generate();
    laptop.node.ledger.trust(key.public(), "pc", None).unwrap();
    let connect = async || {
        let power = Runtime::new().unwrap();
        let us = Endpoint::builder(presets::Minimal).secret_key(key.clone());
        let us = power.spawn(us.bind()).await.unwrap().unwrap();
        let connection = connect_again(&us, &laptop).await;
        (power, us, connection)
    };

    let mut pc = connect().await;
    let job = laptop.start_job_on(&["pc"], LONG_JOB).await;
    for _ in 0..3 {
        let _question = wait_to_be_asked(&pc.2).await;
        pc.0.shutdown_background();
        pc = connect().await;
    }
    wait_to_be_asked(&pc.2).await;
    assert!(!has_said(&job, "not using pc"), "{:?}", job.progress.report().lines);
    pc.0.shutdown_background();
}

#[tokio::test]
async fn a_job_survives_a_machine_that_loses_power() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::doomed("pc").start().await;
    introduce(&laptop, &pc).await;

    let job = laptop.start_job(LONG_JOB);
    wait_until("the pc to be busy", || has_said(&job, "on pc: started")).await;
    pc.pull_the_plug();
    let job = laptop.wait_for(job.number).await.unwrap();
    assert!(job.has_shown("pc failed to do unit"), "{:?}", job.lines);
    for unit in 0..8 {
        assert!(job.results.join(format!("unit-{unit}/state.safetensors")).exists());
    }
}

/// It is back before anyone has noticed that it was gone. A moment later, both
/// units that it had fail, together with our request for one more turn.
#[tokio::test]
async fn a_machine_that_is_soon_back_after_a_crash_goes_on_with_the_job() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine { cpus: 16, ..Machine::doomed("pc") }.start().await;
    introduce(&laptop, &pc).await;

    let two_at_a_time = Job { limits: "cpus = 8", ..LONG_JOB };
    let job = laptop.start_job(two_at_a_time);
    wait_until("the pc to be busy", || has_said(&job, "unit 1 on pc: started")).await;
    let _pc = pc.crash_and_start_again().await;
    let job = laptop.wait_for(job.number).await.unwrap();
    assert!(job.has_shown("pc failed to do unit"), "{:?}", job.lines);
    assert!(!job.has_shown("not using pc"), "{:?}", job.lines);
}

/// The laptop has room for another unit, so nothing but good sense keeps it from
/// starting the same one twice.
#[tokio::test]
async fn a_unit_that_someone_is_repeating_does_not_start_again_when_its_machine_leaves() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine { speed: 4000.0, ..Machine::doomed("pc") }.start().await;
    introduce(&laptop, &pc).await;

    // It takes three seconds on the laptop, which repeats whatever a newcomer
    // does, and half of that on the pc.
    let single_unit =
        Job { run: r#"["train", "6000"]"#, work: "kind = \"map\"\nunits = 1", ..LONG_JOB };
    let job = laptop.start_job(single_unit);
    let is_repeating = || has_said(&job, "unit 0 on laptop: repeating it");
    wait_until("the laptop to repeat it", is_repeating).await;
    pc.pull_the_plug();
    let job = laptop.wait_for(job.number).await.unwrap();
    assert!(job.has_shown("pc failed to do unit 0"), "{:?}", job.lines);
    assert_eq!(job.times_shown("unit 0 on laptop: repeating it"), 1);
    assert_eq!(job.units_started_on("laptop"), 0);
}

#[tokio::test]
async fn a_job_waits_until_a_machine_large_enough_arrives() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine { cpus: 16, ..Machine::named("pc") }.start().await;

    let job = laptop.start_job(Job { limits: "cpus = 16", ..LONG_JOB });
    let is_waiting = || has_said(&job, "waiting for a node that can run this job");
    wait_until("the job to wait", is_waiting).await;
    introduce(&laptop, &pc).await;
    let job = laptop.wait_for(job.number).await.unwrap();
    assert!(job.has_shown("not using laptop: it lends 4 CPUs, but the job needs 16"));
    let started = (job.units_started_on("laptop"), job.units_started_on("pc"));
    assert_eq!(started, (0, 8), "{:?}", job.lines);
}

/// From the second round on, the units also bring the state of the training. So
/// they need more room than the pc was asked for while it was busy.
#[tokio::test]
async fn a_machine_that_was_busy_in_the_first_round_helps_in_the_second() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;
    let endless = Job { run: r#"["train", "1000000"]"#, limits: "cpus = 4", ..LONG_JOB };
    let busy = pc.start_job_on(&["pc"], endless).await;

    let training = Job {
        run: r#"["train", "400"]"#,
        work: "kind = \"rounds\"\nrounds = 2\nunits = 6\nstate = \"state.safetensors\"",
        limits: "cpus = 4",
        ..LONG_JOB
    };
    let manifest = laptop.write_manifest(training);
    // With the scripts, this is a little less than a whole megabyte.
    fs::write(manifest.with_file_name("code").join("words"), vec![0; (1 << 20) - 100]).unwrap();
    let job = laptop.start_from(&manifest).unwrap();
    let is_second = || has_said(&job, "round 1, unit 0 on laptop: started");
    wait_until("the second round", is_second).await;
    busy.cancel();

    let job = laptop.wait_for(job.number).await.unwrap();
    assert!(job.units_started_on("pc") > 0, "{:?}", job.lines);
    assert!(!job.has_shown("failed"), "{:?}", job.lines);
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

    // Each of its units takes eight minutes.
    let endless = Job { run: r#"["train", "1000000"]"#, limits: "cpus = 16", ..LONG_JOB };
    let job = laptop.start_job(endless);
    wait_until("the pc to be busy", || !pc.node.queue.units_of_others().is_empty()).await;
    job.cancel();

    let quick = Job { run: r#"["infer"]"#, limits: "cpus = 16", ..LONG_JOB };
    let job = tokio::time::timeout(Duration::from_secs(10), pc.submit(quick)).await;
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

    let shown = laptop.command(Request::ShowPeers).await.unwrap();
    let advice = format!("run \"mulo trust {}\" there", fingerprint(laptop.node.id));
    assert!(shown.contains(&advice), "{shown}");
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
    assert_eq!(status::peers(&pc.node).unwrap()[0].state, PeerState::Connected { until: None });
}

/// They would not understand each other's messages.
#[tokio::test]
async fn an_owner_hears_that_another_machine_has_another_version() {
    let laptop = Machine::named("laptop").start().await;
    let another_version = vec![b"mulo/0".to_vec()];
    let pc = Endpoint::builder(presets::Minimal).alpns(another_version).bind().await.unwrap();
    let port = pc.bound_sockets().iter().find(|socket| socket.is_ipv4()).unwrap().port();
    let address = Some(([127, 0, 0, 1], port).into());
    let id = pc.id();
    laptop.node.ledger.trust(id, "pc", address).unwrap();
    // It refuses by itself, but only if someone takes the call.
    tokio::spawn(async move {
        while let Some(call) = pc.accept().await {
            let _ = call.await;
        }
    });

    let problem = || laptop.node.network.problem_with(id);
    wait_until("the connection to fail", || problem().is_some()).await;
    let shown = laptop.command(Request::ShowPeers).await.unwrap();
    let advice = "trusted, but it has another version of Mulo: update both machines";
    assert!(shown.contains(advice), "{shown}");
    let advice_for_whoever_is_out_of_reach = "--address";
    assert!(!shown.contains(advice_for_whoever_is_out_of_reach), "{shown}");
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

/// Otherwise a training would lose its machine whenever the two meet again.
#[tokio::test]
async fn whoever_has_said_nothing_yet_does_not_seem_to_refuse_to_go_on_alone() {
    let laptop = Machine::named("laptop").start().await;
    let (us, connection) = connect_to(&laptop).await;
    let network = &laptop.node.network;
    let seems_to_refuse = || network.time_alone_on(us.id()) == Some(Alone::Never);
    wait_until("the laptop to know us", || network.connected().contains(&us.id())).await;
    assert!(!seems_to_refuse());
    say(&connection, INTRODUCTION).await;
    wait_until("the laptop to hear it", seems_to_refuse).await;

    connection.close(0_u32.into(), b"");
    wait_until("the laptop to notice", || network.connected().is_empty()).await;
    assert!(!seems_to_refuse(), "its owner may have changed this by then");
}
