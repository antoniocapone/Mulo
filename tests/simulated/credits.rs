//! Earning credit by working for others, and spending it.

use std::time::Duration;

use mulo::jobs;
use mulo::net::protocol::{Conversation, Message};
use mulo::progress::{End, UnitState};
use mulo::requester::{self, Answer};
use mulo::runner::Outcome;
use mulo::runner::fake::Behaviour;
use mulo::settings::Changes;

use crate::cheaters::TRAINING;
use crate::simulation::{Job, Machine, SimulatedNode, introduce, unit_with, wait_until, your_turn};
use crate::steady::on_a_steady_computer;

/// Work for everybody: any machine can run its units.
pub const SMALL: Job = Job {
    run: r#"["train", "240"]"#,
    work: "kind = \"map\"\nunits = 60",
    limits: "cpus = 1",
    verify: "",
};

/// Its units need a machine with 4 CPUs, and there are more than anybody can
/// run in a few seconds.
const LARGE: Job = Job {
    run: r#"["train", "20"]"#,
    work: "kind = \"map\"\nunits = 1000",
    limits: "cpus = 4",
    verify: "",
};

/// Lets one machine work three times as much as another for a large one that
/// they all want to use. Then it lets both of them and a newcomer use it for
/// some units. Returns how many credits each of the three earned and spent.
pub async fn earn_and_spend(units: usize) -> [(f64, f64); 3] {
    let wanted = Machine::named("wanted").start().await;
    let small = |name, speed| Machine { cpus: 1, speed, ..Machine::named(name) }.start();
    let others = [
        small("generous", 6000.0).await,
        small("modest", 2000.0).await,
        small("new", 2000.0).await,
    ];

    introduce(&wanted, &others[0]).await;
    introduce(&wanted, &others[1]).await;
    // With short units, a slow computer would make all machines look equally fast.
    let (run, work) = (r#"["train", "1000"]"#, "kind = \"map\"\nunits = 30");
    wanted.submit(Job { run, work, ..SMALL }).await.unwrap();

    introduce(&wanted, &others[2]).await;
    compete(&others, units).await;
    others.each_ref().map(|other| {
        let history = wanted.history_with(other);
        (history.received, history.given)
    })
}

/// Lets all these machines ask a large one for more than it can do, until it has
/// done this many units for them. A slow computer only takes longer.
pub async fn compete(machines: &[SimulatedNode; 3], units: usize) {
    let jobs = machines.each_ref().map(|machine| machine.start_job(LARGE));
    let is_enough = || jobs.iter().map(|job| units_done(job)).sum::<usize>() >= units;
    wait_until("the large machine to work for the others", is_enough).await;
    jobs.iter().for_each(|job| job.cancel());
    for job in &jobs {
        job.progress.wait_for_the_end().await;
    }
    // The last units end when the large one notices that nobody wants them.
    tokio::time::sleep(Duration::from_millis(100)).await;
}

fn units_done(job: &jobs::Job) -> usize {
    let is_done = |unit: &&UnitState| matches!(unit, UnitState::DoneBy(_));
    job.progress.report().rounds.iter().flatten().filter(is_done).count()
}

#[tokio::test]
async fn whoever_works_three_times_as_much_gets_three_times_as_much() {
    on_a_steady_computer(|| async {
        let [generous, modest, new] = earn_and_spend(60).await;
        let ((earned, spent), (less, spent_less)) = (generous, modest);
        let (contribution, reward) = (earned / less, spent / spent_less);
        assert!((2.0..4.5).contains(&contribution), "it worked {contribution} times as much");
        assert!((0.6..1.4).contains(&(reward / contribution)), "but got {reward} times as much");
        assert!(new.0 == 0.0 && new.1 > 0.0, "the newcomer got nothing");
    })
    .await;
}

#[tokio::test]
async fn both_sides_agree_on_what_was_earned() {
    on_a_steady_computer(|| async {
        let laptop = Machine::named("laptop").start().await;
        let pc = Machine::named("pc").start().await;
        introduce(&laptop, &pc).await;

        // The pc also counts the moments before and after a unit, which are longer on a
        // slow computer. Next to units of a whole second they matter little.
        let (run, work) = (r#"["train", "2000"]"#, "kind = \"map\"\nunits = 8");
        let job = laptop.submit(Job { run, work, ..SMALL }).await.unwrap();
        let earned = laptop.history_with(&pc).received;
        assert!(earned > 0.0 && earned % 2000.0 == 0.0, "a unit takes 2000 steps: {earned}");
        assert!(job.has_shown(&format!("for {earned:.0} credits")), "{:?}", job.lines);

        // The last receipts may still be on their way.
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(pc.node.ledger.signed_for_by(laptop.node.id).unwrap(), earned);
        let measured = pc.history_with(&laptop).given;
        assert!((0.9..2.0).contains(&(measured / earned)), "{measured} instead of {earned}");
    })
    .await;
}

#[tokio::test]
async fn exaggerating_does_not_pay() {
    let laptop = Machine::named("laptop").start().await;
    let behaviour = Behaviour::ExaggeratesItsSpeed;
    let boaster = Machine { behaviour, ..Machine::named("boaster") }.start().await;
    introduce(&laptop, &boaster).await;

    let job = laptop.submit(SMALL).await.unwrap();
    let units = job.units_started_on("boaster") + job.times_shown("on boaster: repeating");
    let earned = laptop.history_with(&boaster).received;
    assert!(earned <= 240.0 * units as f64, "{earned} for {units} units");
}

#[tokio::test]
async fn a_cheater_loses_the_credit_it_had() {
    let laptop = Machine::named("laptop").start().await;
    let behaviour = Behaviour::DoesHalfTheWork;
    let cheater = Machine { behaviour, ..Machine::named("cheater") }.start().await;
    introduce(&laptop, &cheater).await;
    laptop.node.ledger.record_received(cheater.node.id, 10_000.0).unwrap();

    // Its rounds are so small that every unit of the cheater is checked.
    let job = laptop.submit(TRAINING).await.unwrap();
    assert!(job.has_shown("cheater gave a wrong result"));
    assert_eq!(laptop.history_with(&cheater).debt(), 0.0);
    assert_eq!(cheater.node.ledger.signed_for_by(laptop.node.id).unwrap(), 0.0);
}

#[tokio::test]
async fn work_is_paid_even_if_the_job_is_cancelled() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;

    let job = laptop.start_job(Job { work: "kind = \"map\"\nunits = 1000", ..SMALL });
    wait_until("the pc to be paid", || laptop.history_with(&pc).received > 0.0).await;
    job.cancel();
    assert_eq!(job.progress.wait_for_the_end().await, End::Cancelled);
}

#[tokio::test]
async fn an_owner_can_stop_lending_and_still_run_its_own_jobs() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;

    let never = Changes { hours: Some("never".parse().unwrap()), ..Default::default() };
    pc.node.share(&never).unwrap();
    let job = laptop.submit(SMALL).await.unwrap();
    assert!(job.has_shown("not using pc: its owner is not lending it at the moment"));
    assert_eq!(job.units_started_on("pc"), 0);
    assert!(pc.submit(SMALL).await.unwrap().units_started_on("pc") > 0);
}

/// This is what happens to the only machine with a GPU.
#[tokio::test]
async fn a_machine_that_nobody_can_check_is_paid_at_the_end_of_the_round() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine { kind: "pc", ..Machine::named("pc") }.start().await;
    introduce(&laptop, &pc).await;

    let job = laptop.submit(TRAINING).await.unwrap();
    let units = job.units_started_on("pc");
    assert!(units > 0, "{:?}", job.lines);
    assert_eq!(laptop.history_with(&pc).received, 40.0 * units as f64);
}

/// If all its units waited to be paid until the end, there would be no room for
/// other conversations after 64 of them.
#[tokio::test]
async fn a_machine_that_nobody_can_check_works_as_long_as_there_is_work() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine { kind: "pc", speed: 40_000.0, ..Machine::named("pc") }.start().await;
    introduce(&laptop, &pc).await;

    let work = "kind = \"map\"\nunits = 300";
    let many = Job { run: r#"["infer", "100"]"#, work, limits: "", verify: "" };
    let job = laptop.submit(many).await.unwrap();
    let units = job.units_started_on("pc");
    assert!(units > 150, "the pc only did {units} units of 300");
}

#[tokio::test]
async fn nobody_is_paid_for_more_time_than_we_have_waited() {
    let laptop = Machine::named("laptop").start().await;
    let (unit, store) = (unit_with(&[]), &laptop.node.store);
    let (ours, mut theirs) = Conversation::within_this_node();
    let boasting = async {
        assert!(matches!(theirs.hear().await.unwrap(), Message::AskForTurn(_)));
        theirs.say(&your_turn(1.0)).await.unwrap();
        assert!(matches!(theirs.hear().await.unwrap(), Message::Run(_)));
        theirs.fetch_missing(&[], store).await.unwrap();
        theirs.say(&Message::Started).await.unwrap();
        let outcome = Outcome::Finished { results: Vec::new(), seconds: 1000.0, memory: None };
        theirs.say(&Message::Ended(outcome)).await.unwrap();
        theirs.hand_over(&[], store).await.unwrap();
    };
    let using = async {
        let turn = requester::ask_for_turn(laptop.node.id, ours, &unit.needs).await;
        let Ok(Answer::Granted(mut turn)) = turn else { panic!("it was refused") };
        turn.run(&unit, store, |_| {}).await.unwrap()
    };
    let ((), delivery) = tokio::join!(boasting, using);
    assert!(delivery.work < 100.0, "{} seconds", delivery.work);
}
