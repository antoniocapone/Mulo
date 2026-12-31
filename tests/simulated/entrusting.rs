//! Trainings that wait for their turn on another machine, which may come while their
//! requester is away.

use std::cell::Cell;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use iroh::endpoint::Connection;
use mulo::awake;
use mulo::commands::Request;
use mulo::errands::Found;
use mulo::jobs;
use mulo::machine::Device;
use mulo::net::NodeId;
use mulo::net::protocol::{Conversation, Message};
use mulo::offers::Offer;
use mulo::quantity::Size;
use mulo::runner::MachineInfo;
use mulo::settings::Changes;
use mulo::store::FileHash;
use tokio::time::{sleep, timeout};

use crate::errands::{TRAINING, are_the_same, laptop_and_pc, let_it_work_alone, move_to};
use crate::names::{connect_to, say};
use crate::notices::{wait_for_question, wait_to_be_asked};
use crate::simulation::{
    Job, Machine, SimulatedNode, done_so_far, edit, introduce, wait_to_hear, wait_until,
    wait_until_seen,
};
use crate::taking_back::{lend_again, take_back};

/// It takes long enough for others to arrive behind it.
const LONG: &str = "kind = \"rounds\"\nrounds = 25\nunits = 1\nstate = \"state.safetensors\"";
const ENDLESS: &str = "kind = \"rounds\"\nrounds = 1000\nunits = 1\nstate = \"state.safetensors\"";

/// Whether the machine that keeps a job has all that it needs to do it by itself.
fn is_left(laptop: &SimulatedNode, job: &jobs::Job) -> bool {
    laptop.node.jobs.keepers.of(job.number).is_some_and(|keeper| keeper.is_ready)
}

async fn wait_until_left(laptop: &SimulatedNode, job: &jobs::Job) {
    wait_until("the training to be there", || is_left(laptop, job)).await;
}

/// How many rounds of a job are done on this machine, as far as it knows.
fn rounds_on(pc: &SimulatedNode, requester: NodeId, name: &str) -> u32 {
    pc.node.errands.find(requester, name).map_or(0, |errand| errand.rounds_done())
}

/// What the machine that keeps a job calls it.
fn name_there(laptop: &SimulatedNode, job: &jobs::Job) -> String {
    laptop.node.jobs.keepers.of(job.number).unwrap().name
}

/// Waits until a machine has done all these trainings, and makes sure that each of them waits
/// for the one that comes first. A round that was running already may end.
async fn wait_for_all_in_order(pc: &SimulatedNode, requester: NodeId, trainings: &[(String, u32)]) {
    let rounds = |(name, _): &(String, u32)| rounds_on(pc, requester, name);
    let before: Vec<u32> = trainings.iter().map(rounds).collect();
    wait_until("all trainings", || {
        for (pair, before) in trainings.windows(2).zip(&before[1..]) {
            // In this order, because they go on while we look.
            let (later, earlier) = (rounds(&pair[1]), rounds(&pair[0]));
            let may_be_done = if *before == 0 { 0 } else { before + 1 };
            let has_waited = later <= may_be_done || earlier == pair[0].1;
            assert!(has_waited, "{later} rounds, and {earlier} of the one before it");
        }
        trainings.iter().all(|training| rounds(training) == training.1)
    })
    .await;
}

/// So many that there is no room for two of these inputs.
fn pictures(what: u8) -> Vec<u8> {
    vec![what; 3 << 20]
}

/// The manifest of a training with an input of its own.
fn with_pictures(laptop: &SimulatedNode, what: u8) -> PathBuf {
    let manifest = laptop.write_manifest(TRAINING);
    fs::write(manifest.with_file_name("pictures"), pictures(what)).unwrap();
    edit(&manifest, "[work]", "[inputs]\npictures = \"pictures\"\n[work]");
    edit(&manifest, "[limits]", "[limits]\nresults = \"1MB\"");
    manifest
}

fn has_ended(job: &Arc<jobs::Job>) -> bool {
    job.has_ended()
}

async fn cancel(jobs: &[&Arc<jobs::Job>]) {
    for job in jobs {
        job.cancel();
        job.progress.wait_for_the_end().await;
    }
}

#[tokio::test]
async fn trainings_that_wait_are_done_too_one_after_the_other() {
    let (laptop, pc) = laptop_and_pc().await;
    let undisturbed = laptop.start_job_on(&["laptop"], TRAINING).await;
    laptop.wait_for(undisturbed.number).await.unwrap();
    let first = laptop.start_job_on(&["pc"], Job { work: LONG, ..TRAINING }).await;
    let second = laptop.start_job_on(&["pc"], TRAINING).await;
    let third = laptop.start_job_on(&["pc"], TRAINING).await;
    for job in [&first, &second, &third] {
        wait_until_left(&laptop, job).await;
    }
    let names = [&first, &second, &third].map(|job| name_there(&laptop, job));
    // Each round of the first one is an errand of its own there, but this changes nothing.
    let done = done_so_far(&first);
    wait_until("two more rounds", || done_so_far(&first) >= done + 2).await;
    assert_eq!(pc.node.errands.names_of(laptop.node.id), names);
    assert!(!has_ended(&first), "this computer is too slow for this test");
    let trainings: Vec<_> = names.into_iter().zip([25, 8, 8]).collect();

    let (requester, laptop) = (laptop.node.id, laptop.fall_asleep());
    wait_for_all_in_order(&pc, requester, &trainings).await;
    let laptop = laptop.wake_up().await;
    for job in [&second, &third] {
        let done = laptop.wait_for(job.number).await.unwrap();
        assert!(are_the_same(&done.results, &undisturbed.results));
        assert_eq!(done.times_shown("on pc: done without us (cpu)"), 8);
    }
    laptop.wait_for(first.number).await.unwrap();
    assert_eq!(pc.units_begun(), 25 + 8 + 8, "no round is done twice");
    let credits = laptop.history_with(&pc).received;
    assert!((credits - 41.0 * 400.0).abs() < 1.0, "{credits}");
    let is_empty = || pc.node.errands.names_of(requester).is_empty();
    wait_until("the pc to forget the jobs", is_empty).await;
}

/// The machine only knows this order from us.
#[tokio::test]
async fn our_owner_decides_in_which_order_they_are_done_there() {
    let (laptop, pc) = laptop_and_pc().await;
    let first = laptop.start_job_on(&["pc"], Job { work: LONG, ..TRAINING }).await;
    let second = laptop.start_job_on(&["pc"], TRAINING).await;
    let third = laptop.start_job_on(&["pc"], TRAINING).await;
    for job in [&first, &second, &third] {
        wait_until_left(&laptop, job).await;
    }
    let [one, two, three] = [&first, &second, &third].map(|job| name_there(&laptop, job));
    let requester = laptop.node.id;
    let order = || pc.node.errands.names_of(requester);
    // Their files may arrive in another order.
    wait_until("the old order", || order() == [&one, &two, &three].map(String::clone)).await;

    laptop.command(Request::PutFirst { job: third.number }).await.unwrap();
    wait_until("the new order", || order() == [&three, &one, &two].map(String::clone)).await;
    let _laptop = laptop.fall_asleep();
    wait_for_all_in_order(&pc, requester, &[(three, 8), (one, 25), (two, 8)]).await;
}

/// So they start at once when it comes.
#[tokio::test]
async fn their_files_arrive_before_their_turn() {
    let (laptop, pc) = laptop_and_pc().await;
    let first = laptop.start_job_on(&["pc"], Job { work: ENDLESS, ..TRAINING }).await;
    wait_until("the first round", || done_so_far(&first) >= 1).await;
    let second = laptop.start_from_on(&["pc"], &with_pictures(&laptop, 1)).await;
    let pictures = pc.node.store.path(FileHash::of(&pictures(1)));
    wait_until("the pictures", || pictures.exists()).await;
    assert!(done_so_far(&second) == 0 && !has_ended(&first));
    wait_until_left(&laptop, &second).await;

    cancel(&[&first]).await;
    laptop.wait_for(second.number).await.unwrap();
}

#[tokio::test]
async fn this_machine_sleeps_only_if_all_its_jobs_can_do_without_it() {
    let (laptop, pc) = laptop_and_pc().await;
    let needs_us = || awake::needs_us(&laptop.node);
    assert!(!needs_us(), "there are no jobs");
    let running = laptop.start_job_on(&["pc"], Job { work: ENDLESS, ..TRAINING }).await;
    assert!(needs_us(), "the pc has not even begun");
    wait_until("the pc to begin", || !needs_us()).await;

    let waiting = laptop.start_job_on(&["pc"], TRAINING).await;
    assert!(needs_us(), "the pc does not have the files");
    wait_until("the files to be there", || !needs_us()).await;
    assert!(is_left(&laptop, &waiting) && !has_ended(&running));

    let here = laptop.start_job_on(&["laptop"], Job { work: ENDLESS, ..TRAINING }).await;
    assert!(needs_us(), "nobody else does this one");
    cancel(&[&here]).await;
    assert!(!needs_us());

    // It needs more than three minutes for the first one.
    let_it_work_alone(&pc, "1m").await;
    wait_until("the news from the pc", needs_us).await;
    let_it_work_alone(&pc, "24h").await;
    wait_until("the news from the pc", || !needs_us()).await;
    pc.pull_the_plug();
    wait_until("the pc to be away", needs_us).await;
    cancel(&[&running, &waiting]).await;
}

#[tokio::test]
async fn our_owner_knows_that_those_that_wait_can_do_without_us() {
    let (laptop, _pc) = laptop_and_pc().await;
    let running = laptop.start_job_on(&["pc"], Job { work: ENDLESS, ..TRAINING }).await;
    let waiting = laptop.start_job_on(&["pc"], TRAINING).await;
    let news = "You can switch this machine off: pc goes on with jobs 1 and 2 by itself.";
    let knows = async || laptop.command(Request::ShowJobs).await.unwrap().contains(news);
    wait_until_seen("the good news", knows).await;
    cancel(&[&running, &waiting]).await;
}

/// It has not begun, so there is nothing to lose there.
#[tokio::test]
async fn a_training_that_waits_can_still_begin_elsewhere() {
    let (laptop, pc) = laptop_and_pc().await;
    let first = laptop.start_job_on(&["pc"], Job { work: ENDLESS, ..TRAINING }).await;
    let second = laptop.start_job_on(&["pc"], TRAINING).await;
    wait_until_left(&laptop, &second).await;
    let name = name_there(&laptop, &second);
    laptop.command(move_to(&["laptop"], second.number)).await.unwrap();
    laptop.wait_for(second.number).await.unwrap();
    assert_eq!(laptop.units_begun(), 8);
    let is_gone = || pc.node.errands.find(laptop.node.id, &name).is_none();
    wait_until("the pc to forget it", is_gone).await;
    assert_eq!(rounds_on(&pc, laptop.node.id, &name), 0);
    cancel(&[&first]).await;
}

/// A machine that has time for both does both, as it does when we are here.
#[tokio::test]
async fn a_small_training_runs_beside_a_larger_one_without_us_too() {
    let laptop = Machine::doomed("laptop").start().await;
    let pc = Machine::doomed("pc").start().await;
    introduce(&laptop, &pc).await;
    let half = Job { limits: "cpus = 2", ..TRAINING };
    let first = laptop.start_job_on(&["pc"], Job { work: ENDLESS, ..half }).await;
    let second = laptop.start_job_on(&["pc"], Job { work: ENDLESS, ..half }).await;
    let third = laptop.start_job_on(&["pc"], half).await;
    for job in [&first, &second, &third] {
        wait_until_left(&laptop, job).await;
    }
    let [one, two, three] = [&first, &second, &third].map(|job| name_there(&laptop, job));
    let (requester, _laptop) = (laptop.node.id, laptop.fall_asleep());
    let rounds = |name: &str| rounds_on(&pc, requester, name);
    let before = [rounds(&one), rounds(&two)];
    let (looks, looks_with_a_queue) = (Cell::new(0), Cell::new(0));
    let go_on = || {
        looks.set(looks.get() + 1);
        looks_with_a_queue.set(looks_with_a_queue.get() + pc.node.queue.units().waiting.min(1));
        rounds(&one) > before[0] + 5 && rounds(&two) > before[1] + 5
    };
    wait_until("both to go on", go_on).await;
    assert_eq!(rounds(&three), 0, "there is no room for a third");
    // In the queue it would only keep the units of others from the room that is left.
    assert!(looks_with_a_queue.get() * 4 < looks.get(), "the third one is in the queue");
}

/// The owner of the machine sees that the first one asks for too much, and it can wait. The
/// other one does not have to.
#[tokio::test]
async fn a_training_that_cannot_go_on_keeps_nobody_waiting() {
    let (laptop, pc) = laptop_and_pc().await;
    let first = laptop.start_job_on(&["pc"], Job { work: ENDLESS, ..TRAINING }).await;
    let small = Job { limits: "cpus = 2", ..TRAINING };
    let second = laptop.start_job_on(&["pc"], small).await;
    wait_until_left(&laptop, &first).await;
    wait_until_left(&laptop, &second).await;
    let name = name_there(&laptop, &second);
    let (requester, _laptop) = (laptop.node.id, laptop.fall_asleep());
    wait_until("the laptop to be away", || !pc.node.network.connected().contains(&requester)).await;
    let changes = Changes { cpus: Some(2), ..Changes::default() };
    pc.command(Request::Share(changes)).await.unwrap();
    wait_until("the small one", || rounds_on(&pc, requester, &name) == 8).await;
}

/// The files of those that are there already have to stay.
#[tokio::test]
async fn a_training_without_room_for_its_files_waits_for_us() {
    let (laptop, pc) = laptop_and_pc().await;
    pc.node.store.set_limit(Size(5 << 20));
    let first = laptop.start_job_on(&["pc"], Job { work: ENDLESS, ..TRAINING }).await;
    let second = laptop.start_from_on(&["pc"], &with_pictures(&laptop, 1)).await;
    wait_until_left(&laptop, &second).await;
    let third = laptop.start_from_on(&["pc"], &with_pictures(&laptop, 2)).await;
    wait_to_hear(&third, "pc cannot begin this job without us: it has no room for its files yet")
        .await;
    assert!(!is_left(&laptop, &third) && awake::needs_us(&laptop.node));
    assert!(is_left(&laptop, &second) && pc.node.store.path(FileHash::of(&pictures(1))).exists());

    let done = done_so_far(&first);
    wait_until("the first one to go on", || done_so_far(&first) > done + 2).await;
    assert!(!first.progress.report().lines.iter().any(|line| line.contains("no room")));
    cancel(&[&first, &second, &third]).await;
}

/// It is back before their turn, and gives them another name. So the machine must not do
/// them under the old one too.
#[tokio::test]
async fn a_requester_that_restarts_leaves_them_there_again() {
    let (laptop, pc) = laptop_and_pc().await;
    let first = laptop.start_job_on(&["pc"], Job { work: LONG, ..TRAINING }).await;
    let second = laptop.start_job_on(&["pc"], TRAINING).await;
    let third = laptop.start_job_on(&["pc"], TRAINING).await;
    for job in [&first, &second, &third] {
        wait_until_left(&laptop, job).await;
    }
    let laptop = laptop.crash_and_start_again().await;
    let is_there = |number| laptop.node.jobs.keepers.of(number).is_some_and(|it| it.is_ready);
    wait_until("all to be there again", || (1..=3).all(is_there)).await;
    wait_until("the old ones to go", || pc.node.errands.names_of(laptop.node.id).len() == 3).await;
    for job in [&first, &second, &third] {
        laptop.wait_for(job.number).await.unwrap();
    }
    assert_eq!(pc.units_begun(), 25 + 8 + 8, "no round is done twice");
}

/// It neither begins too early nor loses its place.
#[tokio::test]
async fn a_short_silence_changes_nothing_for_a_training_that_waits() {
    let (laptop, pc) = laptop_and_pc().await;
    let first = laptop.start_job_on(&["pc"], Job { work: LONG, ..TRAINING }).await;
    let second = laptop.start_job_on(&["pc"], TRAINING).await;
    wait_until_left(&laptop, &second).await;
    let done = done_so_far(&first);
    laptop.freeze(Duration::from_millis(1500));
    wait_until("the first one to go on", || done_so_far(&first) > done + 8).await;
    // In this order, because they go on while we look.
    let (later, earlier) = (done_so_far(&second), done_so_far(&first));
    assert!(later == 0 || earlier == 25, "{later} rounds, and {earlier} of the one before it");
    for job in [&first, &second] {
        laptop.wait_for(job.number).await.unwrap();
    }
    assert_eq!(pc.units_begun(), 25 + 8, "no round is done twice");
}

/// We have asked the pc how far it was with it, and it had not begun.
#[tokio::test]
async fn a_training_that_has_only_waited_somewhere_does_not_move_from_there() {
    let (laptop, pc) = laptop_and_pc().await;
    let first = laptop.start_job_on(&["pc"], Job { work: ENDLESS, ..TRAINING }).await;
    let second = laptop.start_job_on(&["pc"], TRAINING).await;
    wait_until_left(&laptop, &second).await;
    let done = done_so_far(&first);
    laptop.freeze(Duration::from_millis(1500));
    wait_until("the first one to go on", || done_so_far(&first) > done + 8).await;
    laptop.command(move_to(&["laptop", "pc"], second.number)).await.unwrap();
    let done = laptop.wait_for(second.number).await.unwrap();
    assert!(!done.has_shown("moving from"), "{:?}", done.lines);
    assert_eq!(laptop.units_begun(), 8);
    cancel(&[&first]).await;
    drop(pc);
}

/// A friend that is much faster than us, but gives us no turn yet. Returns our job, and
/// what it says when it leaves the job there.
async fn leave_with_a_friend(
    laptop: &SimulatedNode,
    connection: &Connection,
) -> (Arc<jobs::Job>, Conversation) {
    say(connection, br#"{"name": "friend", "lent_for": null, "alone": "24h", "revision": 3}"#)
        .await;
    let is_connected = || !laptop.node.workers().is_subset(&[laptop.node.id].into());
    wait_until("the friend to be there", is_connected).await;
    let job = laptop.start_job(TRAINING);
    let is_this = |message: &Message| matches!(message, Message::AskForOffer(_));
    let mut question = wait_for_question(connection, is_this).await;
    let machine = MachineInfo { device: Device::Cpu, kind: "pc".into(), speed: 1e5 };
    let offer = Offer { machine, share: 1.0, cpus: 4, memory: Size::gigabytes(16) };
    question.say(&Message::Offer(offer)).await.unwrap();
    let _no_turn_yet = wait_to_be_asked(connection).await;
    (job, wait_for_question(connection, is_left_here).await)
}

fn is_left_here(message: &Message) -> bool {
    matches!(message, Message::LeaveErrand(_))
}

/// It would only send the same again and again.
#[tokio::test]
async fn a_training_is_left_only_once() {
    let laptop = Machine::named("laptop").start().await;
    let (_us, connection) = connect_to(&laptop).await;
    let (job, mut conversation) = leave_with_a_friend(&laptop, &connection).await;
    assert!(!is_left(&laptop, &job));
    conversation.fetch_missing(&[], &laptop.node.store).await.unwrap();
    conversation.say(&Message::ErrandKept).await.unwrap();
    wait_until_left(&laptop, &job).await;
    let again = wait_for_question(&connection, is_left_here);
    assert!(timeout(Duration::from_secs(3), again).await.is_err());
}

/// Then nobody has to find out how far it has got there.
#[tokio::test]
async fn a_training_that_never_arrived_goes_elsewhere_at_once() {
    let laptop = Machine::named("laptop").start().await;
    let (_us, connection) = connect_to(&laptop).await;
    let (job, conversation) = leave_with_a_friend(&laptop, &connection).await;
    connection.close(0_u32.into(), b"");
    drop(conversation);
    let done = laptop.wait_for(job.number).await.unwrap();
    assert_eq!(laptop.units_begun(), 8);
    assert!(!done.has_shown("by itself"), "{:?}", done.lines);
}

/// Its owner lets it work alone for a second. When we are back, we could leave again at any
/// moment.
#[tokio::test]
async fn a_training_that_a_machine_gave_up_is_left_there_again() {
    let (laptop, pc) = laptop_and_pc().await;
    let first = laptop.start_job_on(&["pc"], Job { work: ENDLESS, ..TRAINING }).await;
    let second = laptop.start_job_on(&["pc"], TRAINING).await;
    wait_until_left(&laptop, &second).await;
    let (requester, name) = (laptop.node.id, name_there(&laptop, &second));
    let has_stopped = || {
        let errand = pc.node.errands.find(requester, &name);
        let found = errand.map(|errand| errand.since(errand.rounds_done()).unwrap());
        matches!(found, Some(Found::Done { problem: Some(_), .. }))
    };
    let_it_work_alone(&pc, "1s").await;
    laptop.freeze(Duration::from_secs(5));
    wait_until("the pc to give up", has_stopped).await;
    let_it_work_alone(&pc, "24h").await;
    wait_until("the training to be there again", || !has_stopped()).await;
    wait_until_left(&laptop, &second).await;
    cancel(&[&first, &second]).await;
}

/// The owner of the machine decides, and Mulo does not even try.
#[tokio::test]
async fn nothing_is_left_with_an_owner_who_does_not_want_it() {
    let (laptop, pc) = laptop_and_pc().await;
    let first = laptop.start_job_on(&["pc"], Job { work: LONG, ..TRAINING }).await;
    let second = laptop.start_job_on(&["pc"], TRAINING).await;
    wait_until_left(&laptop, &second).await;
    // It must not begin one that is there already either.
    let_it_work_alone(&pc, "never").await;
    let _laptop = laptop.fall_asleep();
    wait_until("the machine to be free", || !pc.node.queue.is_used_by_others()).await;
    let begun = pc.units_begun();
    sleep(Duration::from_secs(1)).await;
    assert_eq!(pc.units_begun(), begun);
    drop((first, second));
}

/// This also works if the machine has been switched off in the meantime.
#[tokio::test]
async fn a_machine_that_restarts_still_has_those_that_wait() {
    let (laptop, pc) = laptop_and_pc().await;
    let first = laptop.start_job_on(&["pc"], Job { work: LONG, ..TRAINING }).await;
    let second = laptop.start_job_on(&["pc"], TRAINING).await;
    wait_until_left(&laptop, &first).await;
    wait_until_left(&laptop, &second).await;
    let trainings = [(name_there(&laptop, &first), 25), (name_there(&laptop, &second), 8)];
    let (requester, _laptop) = (laptop.node.id, laptop.fall_asleep());
    wait_until("the laptop to be away", || !pc.node.network.connected().contains(&requester)).await;
    sleep(Duration::from_millis(300)).await;
    let pc = pc.crash_and_start_again().await;
    wait_for_all_in_order(&pc, requester, &trainings).await;
}

/// As long as the machine is not lent, nothing begins. But what is there stays there.
#[tokio::test]
async fn those_that_wait_give_way_to_the_owner_of_the_machine_too() {
    let (laptop, pc) = laptop_and_pc().await;
    let first = laptop.start_job_on(&["pc"], Job { work: LONG, ..TRAINING }).await;
    let second = laptop.start_job_on(&["pc"], TRAINING).await;
    wait_until_left(&laptop, &first).await;
    wait_until_left(&laptop, &second).await;
    let trainings = [(name_there(&laptop, &first), 25), (name_there(&laptop, &second), 8)];
    let (requester, _laptop) = (laptop.node.id, laptop.fall_asleep());
    take_back(&pc, "0s").await;
    wait_until("the machine to be free", || !pc.node.queue.is_used_by_others()).await;
    let begun = pc.units_begun();
    sleep(Duration::from_secs(1)).await;
    assert_eq!(pc.units_begun(), begun);
    lend_again(&pc).await;
    wait_for_all_in_order(&pc, requester, &trainings).await;
}
