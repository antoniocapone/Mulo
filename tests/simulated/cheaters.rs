//! Workers that do not do what they say, and how jobs find them out.

use std::fs;

use mulo::runner::fake::{Behaviour, STATE};

use crate::simulation::{FinishedJob, Job, Machine, introduce, remaining_error};

pub const CHEATERS: [Behaviour; 4] = [
    Behaviour::InventsTheResult,
    Behaviour::SkipsTheWork,
    Behaviour::DoesHalfTheWork,
    Behaviour::AddsNoise,
];

pub const TRAINING: Job = Job {
    run: r#"["train", "40"]"#,
    work: "kind = \"rounds\"\nrounds = 3\nunits = 4\nstate = \"state.safetensors\"",
    limits: "",
    verify: "",
};

pub const INFERENCE: Job = Job {
    run: r#"["infer", "40"]"#,
    work: "kind = \"map\"\nunits = 20",
    limits: "",
    verify: "tolerance = 0.01",
};

fn state_of(job: &FinishedJob) -> Vec<u8> {
    fs::read(job.results.join("state").join(STATE)).unwrap()
}

#[tokio::test]
async fn a_cheater_is_found_and_the_result_is_what_it_would_be_without_it() {
    let laptop = Machine::named("laptop").start().await;
    let alone = laptop.submit(TRAINING).await.unwrap();
    for behaviour in CHEATERS {
        let laptop = Machine::named("laptop").start().await;
        let cheater = Machine { behaviour, ..Machine::named("cheater") }.start().await;
        introduce(&laptop, &cheater).await;

        let job = laptop.submit(TRAINING).await.unwrap();
        assert!(job.has_shown("cheater gave a wrong result"), "{behaviour:?}: {:?}", job.lines);
        assert_eq!(laptop.opinion_of(&cheater), (0, 1), "{behaviour:?}");
        assert!(state_of(&job) == state_of(&alone), "{behaviour:?} has changed the result");
    }
}

#[tokio::test]
async fn different_kinds_of_machine_are_compared_when_the_job_allows_it() {
    for behaviour in CHEATERS {
        let laptop = Machine::named("laptop").start().await;
        let cheater = Machine { behaviour, kind: "pc", ..Machine::named("cheater") }.start().await;
        introduce(&laptop, &cheater).await;

        let job = laptop.submit(INFERENCE).await.unwrap();
        assert_eq!(laptop.opinion_of(&cheater), (0, 1), "{behaviour:?}: {:?}", job.lines);
    }
}

#[tokio::test]
async fn honest_machines_of_different_kinds_are_never_accused() {
    let laptop = Machine::named("laptop").start().await;
    let twin = Machine::named("twin").start().await;
    let pc = Machine { kind: "pc", ..Machine::named("pc") }.start().await;
    introduce(&laptop, &twin).await;
    introduce(&laptop, &pc).await;

    for job in [TRAINING, INFERENCE, TRAINING, INFERENCE] {
        let job = laptop.submit(job).await.unwrap();
        assert!(!job.has_shown("different results"), "{:?}", job.lines);
    }
    let ((twin_confirmed, 0), (pc_confirmed, 0)) =
        (laptop.opinion_of(&twin), laptop.opinion_of(&pc))
    else {
        panic!("someone was accused");
    };
    assert!(twin_confirmed > 0 && pc_confirmed > 0);
}

#[tokio::test]
async fn a_dispute_between_two_others_is_settled_by_a_third() {
    let laptop = Machine { kind: "old laptop", ..Machine::named("laptop") }.start().await;
    let behaviour = Behaviour::DoesHalfTheWork;
    let cheater = Machine { behaviour, ..Machine::named("cheater") }.start().await;
    let (pc, mac) = (Machine::named("pc").start().await, Machine::named("mac").start().await);
    for other in [&cheater, &pc, &mac] {
        introduce(&laptop, other).await;
    }

    let job = laptop.submit(TRAINING).await.unwrap();
    assert_eq!(laptop.opinion_of(&cheater), (0, 1), "{:?}", job.lines);
    assert_eq!((laptop.opinion_of(&pc).1, laptop.opinion_of(&mac).1), (0, 0));
}

#[tokio::test]
async fn a_job_that_never_gives_the_same_result_accuses_nobody() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;

    let guesses = Job { run: r#"["guess", "40"]"#, verify: "", ..INFERENCE };
    let job = laptop.submit(guesses).await.unwrap();
    assert_eq!(job.times_shown("gives a different result every time"), 1, "{:?}", job.lines);
    assert_eq!(laptop.opinion_of(&pc), (0, 0));
}

#[tokio::test]
async fn a_machine_with_a_good_record_is_checked_less() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;

    let checked = |job: FinishedJob| job.times_shown("to compare the results");
    let of_a_newcomer = checked(laptop.submit(INFERENCE).await.unwrap());
    for _ in 0..1000 {
        laptop.node.ledger.record_confirmed(pc.node.id).unwrap();
    }
    let of_an_old_friend = checked(laptop.submit(INFERENCE).await.unwrap());
    assert!(of_a_newcomer >= 3 && of_an_old_friend <= 2, "{of_a_newcomer}, {of_an_old_friend}");
}

#[tokio::test]
async fn the_author_of_a_job_can_ask_to_repeat_everything() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine { cpus: 2, ..Machine::named("pc") }.start().await;
    introduce(&laptop, &pc).await;
    for _ in 0..1000 {
        laptop.node.ledger.record_confirmed(pc.node.id).unwrap();
    }

    let job = laptop.submit(Job { verify: "replicate = 1.0", ..INFERENCE }).await.unwrap();
    let units = job.units_started_on("pc");
    assert_eq!(job.times_shown("to compare the results"), units);
    let summary = format!("pc: {units} units, {units} confirmed by another machine");
    assert!(job.has_shown(&summary), "{:?}", job.lines);
}

/// The laptop cannot repeat what the only machine of another kind did, but it
/// can see whether training helped.
#[tokio::test]
async fn the_job_s_own_check_stops_a_machine_that_nobody_can_repeat() {
    // With this many, there is always more to do.
    let work = TRAINING.work.replace("units = 4", "units = 12");
    let training = Job { work: &work, verify: r#"check = ["check"]"#, ..TRAINING };
    for behaviour in [Behaviour::InventsTheResult, Behaviour::SkipsTheWork] {
        let laptop = Machine::named("laptop").start().await;
        let cheater = Machine { behaviour, kind: "pc", ..Machine::named("cheater") }.start().await;
        introduce(&laptop, &cheater).await;

        let job = laptop.submit(training).await.unwrap();
        let is_left_out = |line: &String| {
            line.starts_with("not using cheater: it failed 2 times in a row")
                && line.ends_with("the job's check refuses it: training did not help")
        };
        let moment = job.lines.iter().position(is_left_out).expect("nobody stops the cheater");
        // A unit that it already had may still start before this round is over.
        let later = job.lines[moment..].iter().skip_while(|line| !line.ends_with("to go"));
        let comes_back = later.into_iter().any(|line| line.contains("on cheater: started"));
        assert!(!comes_back, "{behaviour:?}: {:?}", job.lines);
        assert!(remaining_error(&job.results) < 1.0);
    }
}

#[tokio::test]
async fn a_job_does_not_wait_for_the_opinion_of_a_much_slower_machine() {
    let laptop = Machine { speed: 1.0, kind: "old laptop", ..Machine::named("laptop") };
    let laptop = laptop.start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;

    // The laptop would take 40 seconds for a single unit.
    let job = laptop.submit(Job { work: "kind = \"map\"\nunits = 3", ..INFERENCE });
    let job = tokio::time::timeout(std::time::Duration::from_secs(20), job).await;
    let job = job.expect("the job is waiting for the laptop").unwrap();
    assert!(job.has_shown("pc: 3 units, 0 confirmed by another machine"), "{:?}", job.lines);
}
