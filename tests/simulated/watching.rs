//! Watching what the scripts of a job print, wherever they run.

use std::collections::BTreeSet;
use std::fs;
use std::sync::Arc;

use mulo::control;
use mulo::jobs;
use mulo::log;
use mulo::net;
use mulo::net::protocol::{Conversation, Message};
use mulo::quantity::Size;
use mulo::requester::{self, Answer, Failure, News};
use mulo::runner::Outcome;
use mulo::screen::{Update, note};
use mulo::store::Store;
use mulo::terminal::Tab;
use mulo::text::printable;
use serde_json::json;

use crate::page::Browser;
use crate::simulation::{
    Job, Machine, SimulatedNode, done_so_far, introduce, unit_with, wait_until, your_turn,
};

/// Its script fills a progress bar, in a tenth of a second for each round.
const TRAINING: Job = Job {
    run: r#"["draw", "200"]"#,
    work: "kind = \"rounds\"\nrounds = 3\nunits = 1\nstate = \"state.safetensors\"",
    limits: "cpus = 4",
    verify: "",
};
/// This one takes more than a second.
const SLOW: Job = Job { run: r#"["draw", "3000"]"#, ..ONE_ROUND };
const MANY_ROUNDS: &str =
    "kind = \"rounds\"\nrounds = 1000\nunits = 1\nstate = \"state.safetensors\"";
const ONE_ROUND: Job = Job {
    work: "kind = \"rounds\"\nrounds = 1\nunits = 1\nstate = \"state.safetensors\"",
    ..TRAINING
};
/// Its two units run at the same time, for longer than any test.
const TWO_AT_ONCE: Job = Job {
    run: r#"["draw", "1000000"]"#,
    work: "kind = \"map\"\nunits = 2",
    limits: "cpus = 2",
    verify: "",
};
const FULL: &str = "100%|####################|";

/// Watches a job as `mulo watch` does, until it ends or something else is over.
async fn watch(
    node: &SimulatedNode,
    job: &jobs::Job,
    screen: Option<usize>,
) -> Result<Vec<Update>, String> {
    let folder = &node.node.folder;
    let is_listening = || folder.join("control.sock").exists();
    if !is_listening() {
        node.listen();
        wait_until("the node to listen", is_listening).await;
    }
    let mut updates = Vec::new();
    let show = |update| {
        updates.push(update);
        Ok(())
    };
    let end = control::watch(folder, job.number, screen, show).await;
    end.map(|()| updates).map_err(|error| format!("{error:#}"))
}

/// The lines that have ended, without colours.
fn plain(updates: &[Update]) -> Vec<String> {
    updates.iter().flat_map(|update| &update.lines).map(|line| printable(line)).collect()
}

/// What is on a screen of a job now.
fn screen_of(job: &jobs::Job, number: usize) -> Update {
    job.terminal.find(number).unwrap().screen.after(0).0
}

#[tokio::test]
async fn a_progress_bar_is_seen_while_it_moves() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;
    let job = laptop.start_job_on(&["pc"], SLOW).await;
    let updates = watch(&laptop, &job, None).await.unwrap();
    let bars: BTreeSet<&String> = updates.iter().flat_map(|update| &update.unfinished).collect();
    let in_colour = bars.iter().filter(|bar| bar.contains("%|\x1b[32m#")).count();
    assert!(in_colour >= 3, "{bars:#?}");

    // The job itself only says how the bar was at the end, and its log has no colours.
    let job = laptop.wait_for(job.number).await.unwrap();
    assert_eq!(job.times_shown("%|"), 1, "{:?}", job.lines);
    assert!(job.has_shown(&format!("round 0, unit 0 on pc: {FULL}")), "{:?}", job.lines);
    let log = fs::read_to_string(log::place(&job.results)).unwrap();
    assert!(log.contains(FULL) && !log.contains('\x1b'), "{log}");
}

#[tokio::test]
async fn whoever_watches_sees_one_round_after_the_other() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;
    let job = laptop.start_job_on(&["pc"], TRAINING).await;
    let lines = plain(&watch(&laptop, &job, None).await.unwrap());
    let round =
        |round| [format!("── round {round} on pc (cpu) ──"), "draw: 200 steps".into(), FULL.into()];
    let mut expected: Vec<String> = (0..3).flat_map(round).collect();
    expected.push("── job 1 is done ──".into());
    // It may have come before the first round.
    let first = lines.iter().position(|line| line.contains("round 0")).unwrap();
    assert_eq!(lines[first..], expected);
    assert_eq!(job.terminal.tabs().len(), 1);

    // Whoever comes later still finds all that there was.
    let later = plain(&watch(&laptop, &job, Some(1)).await.unwrap());
    assert_eq!(later, expected);
}

#[tokio::test]
async fn a_script_that_prints_too_fast_slows_nobody_down() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;
    let shouting =
        Job { run: r#"["shout", "100000"]"#, work: "kind = \"map\"\nunits = 1", ..TRAINING };
    let job = laptop.start_job_on(&["pc"], shouting).await;
    laptop.wait_for(job.number).await.unwrap();
    // A title, how many lines come, and all of them.
    let (update, lines_so_far) = job.terminal.find(1).unwrap().screen.after(0);
    assert_eq!(update.lines.last().unwrap(), "line 99999");
    assert_eq!((lines_so_far, update.lost + update.lines.len()), (100_002, 100_002));

    // Whatever has not arrived is counted.
    let log = fs::read_to_string(log::place(&job.results)).unwrap();
    let gaps = log.lines().filter_map(|line| line.strip_suffix(" lines missing here ──"));
    let missing: usize =
        gaps.map(|line| line.rsplit(' ').next().unwrap().parse::<usize>().unwrap()).sum();
    // Its first line says how many come.
    let is_of_the_script = |line: &&str| line.contains(": line ") || line.contains(": shout: ");
    let arrived = log.lines().filter(is_of_the_script).count();
    assert!(missing > 0 && arrived >= 1000, "{missing} are missing, and {arrived} arrived");
    assert_eq!(missing + arrived, 100_001);
}

#[tokio::test]
async fn scripts_that_run_at_the_same_time_have_a_screen_each() {
    let laptop = Machine::named("laptop").start().await;
    let job = laptop.start_job(TWO_AT_ONCE);
    let running = || job.terminal.tabs().iter().filter(|tab| tab.is_running).count();
    wait_until("both units", || running() == 2).await;
    let screens = [1, 2].map(|number| screen_of(&job, number).lines[0].clone());
    let mut units: Vec<&str> = screens.iter().map(|title| title.as_str()).collect();
    units.sort_unstable();
    assert_eq!(units, [0, 1].map(|unit| note(&format!("unit {unit} on laptop (cpu)"))));

    let cancel = async {
        wait_until("someone to watch", || laptop.node.folder.join("control.sock").exists()).await;
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        job.cancel();
    };
    let (seen, ()) = tokio::join!(watch(&laptop, &job, Some(2)), cancel);
    let lines = plain(&seen.unwrap());
    assert!(lines[0].contains("this is screen 2. Choose another one with --screen: 1 is unit "));
    assert!(screens[1].contains(&lines[1]), "{lines:?}");
    assert_eq!(lines.last().unwrap(), "── job 1 was cancelled ──");
    let error = watch(&laptop, &job, Some(3)).await.unwrap_err();
    assert_eq!(error, "there is no screen 3: they go from 1 to 2");
}

/// Its last words are still there, and the next unit writes below them.
#[tokio::test]
async fn a_script_that_is_stopped_leaves_its_progress_bar_where_it_was() {
    let laptop = Machine::named("laptop").start().await;
    let job = laptop.start_job(Job { run: r#"["draw", "1000000"]"#, ..ONE_ROUND });
    let shows_a_bar = |tab: &Tab| !tab.screen.after(0).0.unfinished.is_empty();
    wait_until("the bar", || job.terminal.tabs().iter().any(shows_a_bar)).await;
    job.cancel();
    job.progress.wait_for_the_end().await;
    // The job does not wait for its unit, which stops a moment later.
    wait_until("the unit to stop", || !job.terminal.tabs()[0].is_running).await;
    let screen = screen_of(&job, 1);
    assert_eq!(screen.unfinished, [""; 0]);
    assert!(printable(screen.lines.last().unwrap()).starts_with("  0%|"), "{screen:?}");
}

#[tokio::test]
async fn a_job_can_be_watched_before_its_turn_comes() {
    let laptop = Machine::named("laptop").start().await;
    let first = laptop.start_job(SLOW);
    wait_until("the first one to start", || !first.terminal.tabs().is_empty()).await;
    let second = laptop.start_job(ONE_ROUND);
    let lines = plain(&watch(&laptop, &second, None).await.unwrap());
    let titles = ["── no script of job 2 is running yet ──", "── round 0 on laptop (cpu) ──"];
    assert_eq!(lines[..2], titles);
}

#[tokio::test]
async fn whoever_watches_too_late_hears_where_to_look() {
    let laptop = Machine::named("laptop").start().await;
    let job = laptop.start_job(TRAINING);
    laptop.wait_for(job.number).await.unwrap();
    let laptop = laptop.crash_and_start_again().await;
    let error = watch(&laptop, &job, None).await.unwrap_err();
    let place = log::place(&job.results).display().to_string();
    assert!(error.contains("no script of job 1 has run since") && error.ends_with(&place));
}

/// Earlier versions of Mulo would take a message that they do not know for a mistake.
#[tokio::test]
async fn a_requester_with_an_old_version_gets_only_lines_that_have_ended() {
    let pc = Machine::named("pc").start_alone().await;
    let stranger = iroh::SecretKey::generate().public();
    let (mut ours, theirs) = Conversation::within_this_node();
    let mut unit = unit_with(&[]);
    unit.run = ["draw", "2000"].map(String::from).into();
    let ask = async move {
        ours.say(&Message::AskForTurn(unit.needs.clone())).await.unwrap();
        assert!(matches!(ours.hear().await.unwrap(), Message::YourTurn(_)));
        ours.say(&Message::Run(Box::new(unit.clone()))).await.unwrap();
        let mut lines = Vec::new();
        loop {
            match ours.hear().await.unwrap() {
                Message::SendFiles(_) | Message::Started => {}
                Message::Output(line) => lines.push(line),
                Message::Ended(_) => return lines,
                other => panic!("it does not know {other:?}"),
            }
        }
    };
    let (_, lines) = tokio::join!(net::answer(&pc.node, stranger, theirs), ask);
    assert_eq!(lines, ["draw: 2000 steps", FULL]);
}

#[tokio::test]
async fn the_lines_of_a_worker_with_an_old_version_are_shown_too() {
    let (mut old, ours) = Conversation::within_this_node();
    let work = async move {
        assert!(matches!(old.hear().await.unwrap(), Message::AskForTurn(_)));
        old.say(&your_turn(100.0)).await.unwrap();
        assert!(matches!(old.hear().await.unwrap(), Message::Run(_)));
        let end = Message::Ended(Outcome::failed("no luck"));
        let output = ["step 1", "\x1b[2Jstep 2"].map(|line| Message::Output(line.into()));
        let [one, two] = output;
        for message in [Message::SendFiles(Vec::new()), Message::Started, one, two, end] {
            old.say(&message).await.unwrap();
        }
    };
    let folder = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(folder.path().into(), Size::gigabytes(1)).unwrap());
    let (unit, friend) = (unit_with(&[]), iroh::SecretKey::generate().public());
    let mut shown = Vec::new();
    let show = |news| {
        if let News::Printed(update) = news {
            shown.push(update);
        }
    };
    let ask = async {
        let turn = requester::ask_for_turn(friend, ours, &unit.needs).await;
        let Ok(Answer::Yes(mut turn)) = turn else { panic!("it was refused a turn") };
        turn.run(&unit, &store, show).await
    };
    let (result, ()) = tokio::join!(ask, work);
    assert!(matches!(result, Err(Failure::Unit(reason)) if reason == "no luck"));
    assert_eq!(plain(&shown), ["step 1", "step 2"]);
}

#[tokio::test]
async fn the_page_shows_what_is_new_on_a_screen() {
    let laptop = Machine::named("laptop").start().await;
    let page = Browser::open(&laptop).await;
    let job = laptop.start_job(TRAINING);
    laptop.wait_for(job.number).await.unwrap();
    let screens = &page.status().await["jobs"][0]["screens"];
    let us = json!({"name": "laptop", "fingerprint": net::fingerprint(laptop.node.id)});
    assert_eq!(screens, &json!([{"number": 1, "unit": 0, "worker": us, "is_running": false}]));

    // Three rounds, with a title, a line and a bar for each.
    let all = page.ask("/screen?job=1&screen=1").await;
    assert_eq!((&all["seen"], &all["unfinished"]), (&json!(9), &json!([])));
    assert_eq!(all["lines"][0], note("round 0 on laptop (cpu)"));
    let what_is_new = format!("/screen?job=1&screen=1&id={}&seen=8", all["id"]);
    assert_eq!(page.ask(&what_is_new).await["lines"], json!([all["lines"][8]]));

    let watch = json!({"Watch": {"job": 1, "screen": null}});
    assert_eq!(page.command(watch).await.unwrap_err(), "only a terminal can do this");
}

/// Otherwise the new lines would go below the old ones, and some would be missing.
#[tokio::test]
async fn a_page_that_stays_open_begins_again_when_the_node_does() {
    let laptop = Machine::named("laptop").start().await;
    let job = laptop.start_job(Job { work: MANY_ROUNDS, ..TRAINING });
    wait_until("two rounds", || done_so_far(&job) >= 2).await;
    let page = Browser::open(&laptop).await;
    let old = page.ask("/screen?job=1&screen=1").await;

    let laptop = laptop.crash_and_start_again().await;
    let job = laptop.node.jobs.find(job.number).unwrap();
    wait_until("two more", || done_so_far(&job) >= 4).await;
    let page = Browser::open(&laptop).await;
    let news = page.ask(&format!("/screen?job=1&screen=1&id={}&seen=3", old["id"])).await;
    assert_ne!(news["id"], old["id"]);
    assert_eq!(news["seen"], news["lines"].as_array().unwrap().len(), "{news}");
}

#[tokio::test]
async fn a_job_that_is_resumed_prints_below_what_was_there() {
    let laptop = Machine::named("laptop").start().await;
    let job = laptop.start_job(Job { work: MANY_ROUNDS, ..TRAINING });
    wait_until("the first round", || done_so_far(&job) >= 1).await;
    job.cancel();
    job.progress.wait_for_the_end().await;
    let before = screen_of(&job, 1).lines;

    let job = laptop.start_again(job.number).unwrap();
    wait_until("another round", || screen_of(&job, 1).lines.len() > before.len() + 3).await;
    assert_eq!(screen_of(&job, 1).lines[..before.len()], before);
}
