//! A command of the owner that runs when a job ends, for example to send a message.

use std::fs;
use std::path::PathBuf;

use mulo::commands::Request;
use mulo::control;
use mulo::own_command::{self, OwnCommand, Wish};
use mulo::settings::Settings;

use crate::errands::{TRAINING, laptop_and_pc};
use crate::simulation::{Job, Machine, SimulatedNode, done_so_far, introduce, wait_until};

/// What the command writes in a file, one line for each time that it runs.
const COMMAND: &str =
    r#"echo "$MULO_NEWS|$MULO_JOB|$MULO_NAME|$MULO_END|$MULO_REASON|$MULO_RESULTS" >> "$FILE""#;

/// Chooses the command, as its owner would, and returns the file where it writes.
async fn choose(machine: &SimulatedNode, for_others_too: bool) -> PathBuf {
    let file = machine.node.folder.join("told");
    let command = COMMAND.replace("$FILE", &file.display().to_string());
    machine.tell_when_jobs_end();
    let wish = Wish::Choose(OwnCommand { command, for_others_too });
    own_command::carry_out(&machine.node, wish).await.unwrap();
    file
}

fn told(file: &PathBuf) -> Vec<String> {
    let text = fs::read_to_string(file).unwrap_or_default();
    text.lines().map(str::to_owned).collect()
}

#[tokio::test]
async fn a_command_of_the_owner_runs_when_a_job_ends() {
    let laptop = Machine::named("laptop").start().await;
    let file = choose(&laptop, false).await;
    let good = laptop.start_job(TRAINING);
    laptop.wait_for(good.number).await.unwrap();
    let cancelled = laptop.start_job(Job { run: r#"["train", "100000"]"#, ..TRAINING });
    laptop.command(Request::Cancel { job: cancelled.number }).await.unwrap();
    let bad = laptop.start_job(Job { run: r#"["stumble", "0"]"#, ..TRAINING });
    assert!(laptop.wait_for(bad.number).await.is_err());
    wait_until("both messages", || told(&file).len() >= 2).await;

    let lines = told(&file);
    let (number, results) = (good.number, good.results.display());
    assert!(
        lines[0].starts_with(&format!("Job {number}, job, is done: the best loss is ")),
        "{lines:?}"
    );
    assert!(lines[0].ends_with(&format!("|{number}|job|done||{results}")), "{lines:?}");
    assert!(lines[1].starts_with(&format!("Job {}, job, has failed: ", bad.number)), "{lines:?}");
    assert!(lines[1].contains("|failed|"), "{lines:?}");
}

/// The requester cannot do it, because it is switched off.
#[tokio::test]
async fn a_machine_tells_about_a_training_that_it_did_alone() {
    let (laptop, pc) = laptop_and_pc().await;
    let file = choose(&pc, true).await;
    // It ends early, and both of them see it.
    let work = format!("{}\npatience = 3", TRAINING.work);
    let diverging = Job { run: r#"["diverge", "2"]"#, work: &work, ..TRAINING };
    let together = laptop.start_job_on(&["pc"], diverging).await;
    assert!(laptop.wait_for(together.number).await.is_err());
    let job = laptop.start_job_on(&["pc"], TRAINING).await;
    wait_until("the first round", || done_so_far(&job) >= 1).await;
    let laptop = laptop.fall_asleep();
    wait_until("the message", || !told(&file).is_empty()).await;
    let line = told(&file).remove(0);
    assert!(line.starts_with("A training of laptop, job, is done: the best loss is "), "{line}");
    assert!(line.ends_with("||job|done||"), "{line}");

    // It is the same training, so there is nothing new to tell.
    let pc = pc.crash_and_start_again().await;
    pc.tell_when_jobs_end();
    let laptop = laptop.wake_up().await;
    introduce(&laptop, &pc).await;
    laptop.wait_for(job.number).await.unwrap();
    assert_eq!(told(&file).len(), 1);
}

#[tokio::test]
async fn an_owner_who_only_wants_to_hear_of_their_own_jobs_hears_of_no_others() {
    let (laptop, pc) = laptop_and_pc().await;
    let file = choose(&pc, false).await;
    let job = laptop.start_job_on(&["pc"], TRAINING).await;
    wait_until("the first round", || done_so_far(&job) >= 1).await;
    let requester = laptop.node.id;
    let _laptop = laptop.fall_asleep();
    let errands = &pc.node.errands;
    // If the laptop had just sent another round, that is a new errand.
    let rounds_done =
        || Some(errands.find(requester, errands.names_of(requester).first()?)?.rounds_done());
    wait_until("the last round", || rounds_done() == Some(8)).await;
    let own = pc.start_job(TRAINING);
    pc.wait_for(own.number).await.unwrap();
    wait_until("the message", || !told(&file).is_empty()).await;
    assert!(told(&file)[0].starts_with("Job "), "{:?}", told(&file));
}

/// Whoever got into the page could otherwise do anything with this computer.
#[tokio::test]
async fn the_page_cannot_choose_the_command() {
    let laptop = Machine::named("laptop").start().await;
    let chosen = OwnCommand { command: "echo hello".into(), for_others_too: false };
    for wish in [Wish::Choose(chosen), Wish::Try, Wish::Never, Wish::Show] {
        // The page and this get their answers in the same way.
        let error = laptop.command(Request::Notify(wish)).await.unwrap_err();
        assert_eq!(error, "only a terminal can do this");
    }
    assert_eq!(Settings::load(&laptop.node.folder).unwrap().notify, None);
}

#[tokio::test]
async fn a_command_is_chosen_tried_and_removed_from_the_terminal() {
    let laptop = Machine::named("laptop").start().await;
    laptop.listen();
    let folder = laptop.node.folder.clone();
    wait_until("the node to listen", || folder.join("control.sock").exists()).await;
    let ask = async |wish| {
        let mut lines = Vec::new();
        let show = |line| {
            lines.push(line);
            Ok(())
        };
        let end = control::ask(&folder, Request::Notify(wish), show).await;
        end.map(|()| lines.join("\n")).map_err(|error| format!("{error:#}"))
    };
    let choose =
        |command: &str| Wish::Choose(OwnCommand { command: command.into(), for_others_too: false });
    assert!(ask(Wish::Try).await.unwrap_err().contains("there is no command yet"));
    assert!(ask(choose("  ")).await.is_err());
    ask(choose("echo \"$MULO_NEWS\"")).await.unwrap();
    assert!(Settings::load(&folder).unwrap().notify.is_some(), "it must outlive the node");
    assert!(ask(Wish::Show).await.unwrap().contains("  echo \"$MULO_NEWS\""));
    assert_eq!(ask(Wish::Try).await.unwrap(), "Job 0, trial, is done\nThe command has ended well.");
    ask(choose("echo no network >&2; exit 7")).await.unwrap();
    let error = ask(Wish::Try).await.unwrap_err();
    assert!(error.contains("7") && error.ends_with("It has said:\nno network"), "{error}");
    ask(Wish::Never).await.unwrap();
    assert!(ask(Wish::Show).await.unwrap().contains("No command"));
}
