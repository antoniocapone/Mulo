//! What our owner hears about how long a job still takes, and about what its units
//! needed.

use mulo::commands::Request;
use mulo::progress::UnitState;
use serde_json::json;

use crate::page::Browser;
use crate::simulation::{Job, Machine, has_said, introduce, wait_until};

/// The units run one at a time, for a second each.
const UNITS: Job = Job {
    run: r#"["train", "2000"]"#,
    work: "kind = \"map\"\nunits = 4",
    limits: "cpus = 4",
    verify: "",
};
const TRAINING: Job = Job {
    work: "kind = \"rounds\"\nrounds = 4\nunits = 1\nstate = \"state.safetensors\"",
    ..UNITS
};

#[tokio::test]
async fn our_owner_sees_how_long_a_job_is_still_going_to_work() {
    let laptop = Machine::named("laptop").start().await;
    let page = Browser::open(&laptop).await;
    for (job, state) in [(UNITS, "1 of 4 units done"), (TRAINING, "1 of 4 rounds done")] {
        let job = laptop.start_job(job);
        assert_eq!(job.time_left(), None, "nobody can know yet");
        wait_until("the first quarter", || job.describe() == state).await;
        wait_until("a forecast", || job.time_left().is_some()).await;
        let shown = laptop.command(Request::ShowJobs).await.unwrap();
        let title = shown.lines().find(|line| line.contains(state)).unwrap();
        assert!(title.ends_with(", about 10 seconds left"), "{shown}");
        assert_eq!(page.status().await["jobs"][0]["time_left"], json!("about 10 seconds"));

        laptop.wait_for(job.number).await.unwrap();
        assert_eq!(page.status().await["jobs"][0]["time_left"], json!(null));
    }
    let training = laptop.wait_for(2).await.unwrap();
    assert!(training.has_shown("round 0 is done, 3 to go in about 10 seconds"));
    assert!(training.lines.contains(&"round 3 is done, 0 to go".into()), "{:?}", training.lines);
}

/// The pc needs two seconds for a unit, and has never done one for this job.
#[tokio::test]
async fn of_a_machine_that_has_just_begun_only_its_speed_is_known() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine { speed: 1000.0, ..Machine::named("pc") }.start().await;
    introduce(&laptop, &pc).await;
    let job = laptop.start_job(Job { work: "kind = \"map\"\nunits = 8", ..UNITS });
    wait_until("a forecast", || job.time_left().is_some()).await;
    let units = job.progress.report().rounds[0].clone();
    assert!(units.contains(&UnitState::DoneBy(laptop.node.id)), "{units:?}");
    assert!(!units.contains(&UnitState::DoneBy(pc.node.id)), "{units:?}");
}

#[tokio::test]
async fn nobody_can_say_when_a_job_ends_while_no_machine_works_on_it() {
    let laptop = Machine::doomed("laptop").start().await;
    let news = ["pc: this job runs only there", "tablet: it can go on with this job by itself"];
    for (name, job, news) in [("pc", UNITS, news[0]), ("tablet", TRAINING, news[1])] {
        let machine = Machine::doomed(name).start().await;
        introduce(&laptop, &machine).await;
        let job = laptop.start_job_on(&[name], job).await;
        wait_until("a forecast", || job.time_left().is_some()).await;
        machine.pull_the_plug();
        wait_until("the news", || has_said(&job, &format!("waiting for {news}"))).await;
        assert_eq!(job.time_left(), None);
        job.cancel();
    }
}

#[tokio::test]
async fn a_job_says_what_its_units_have_needed_at_most() {
    let laptop = Machine::named("laptop").start().await;
    let job = Job { run: r#"["train", "300"]"#, limits: "timeout = \"7m\"", ..UNITS };
    let job = laptop.submit(job).await.unwrap();
    let news = "no unit took more than 1 second, of the 7m that it could, nor more than 300 MB of \
                memory, of 2GB";
    assert!(job.lines.contains(&news.into()), "{:?}", job.lines);
}
