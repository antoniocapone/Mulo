//! Machines whose GPU has enough memory for a job, or has too little, or has it in use.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::Result;
use mulo::commands::Request;
use mulo::quantity::Size;
use tokio::time::{Instant, sleep};

use crate::names::{OLD_VERSION, connect_to, say};
use crate::simulation::{Job, Machine, has_said, introduce, wait_to_hear, wait_until};

/// It takes about twenty seconds.
const JOB: Job = Job {
    run: r#"["train", "40000"]"#,
    work: "kind = \"map\"\nunits = 1",
    limits: "cpus = 4\ngpu = \"required\"\ngpu_memory = \"6GB\"",
    verify: "",
};
const SHORT: Job = Job { run: r#"["train", "100"]"#, ..JOB };

/// A machine with a GPU of 8 GB, whose driver answers in this way.
fn with_a_gpu(name: &'static str, ask: fn(&str) -> Result<String>) -> Machine {
    Machine { ask_gpu: Some(ask), gpu_memory: Some(Size::gigabytes(8)), ..Machine::named(name) }
}

fn answer(free: &AtomicU64) -> Result<String> {
    Ok(format!("{} MiB", free.load(Ordering::SeqCst)))
}

/// Nobody uses it.
fn all_is_free(_: &str) -> Result<String> {
    Ok("8000 MiB".into())
}

#[tokio::test]
async fn a_gpu_that_is_too_small_is_left_out() {
    let laptop = with_a_gpu("laptop", all_is_free).start().await;
    let small = laptop.submit(SHORT).await.unwrap();
    assert!(small.has_shown("(cuda)"), "{:?}", small.lines);

    let limits = "gpu = \"required\"\ngpu_memory = \"12GB\"";
    let job = laptop.start_job(Job { limits, ..SHORT });
    wait_to_hear(&job, "its GPU has 8GB of memory, but the job needs 12GB").await;
    job.cancel();
    let manifest = laptop.write_manifest(Job { limits, ..SHORT });
    let ask = Request::ShowCandidates { manifest, units: None, first: false };
    let shown = laptop.command(ask).await.unwrap();
    assert!(shown.contains("its GPU has 8GB of memory"), "{shown}");

    // Whoever can do without a GPU does not mind.
    let limits = "gpu = \"preferred\"\ngpu_memory = \"12GB\"";
    let job = laptop.submit(Job { limits, ..SHORT }).await.unwrap();
    assert!(job.has_shown("(cpu)") && !job.has_shown("(cuda)"), "{:?}", job.lines);
}

#[tokio::test(start_paused = true)]
async fn a_gpu_that_is_full_is_asked_again_later() {
    static FREE: AtomicU64 = AtomicU64::new(3000);
    let laptop = with_a_gpu("laptop", |_| answer(&FREE)).start_alone().await;
    let started = Instant::now();
    let job = laptop.start_job(SHORT);
    wait_to_hear(&job, "something else is using its GPU, which has less than 6GB").await;
    sleep(Duration::from_secs(20)).await;
    assert_eq!(laptop.units_begun(), 0);
    FREE.store(7000, Ordering::SeqCst);
    laptop.wait_for(job.number).await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(80), "{:?}", started.elapsed());
}

/// The program of the round before this one needs a moment to give it back.
#[tokio::test(start_paused = true)]
async fn memory_that_is_about_to_be_free_is_worth_waiting_for() {
    static FREE: AtomicU64 = AtomicU64::new(3000);
    let laptop = with_a_gpu("laptop", |_| answer(&FREE)).start_alone().await;
    let job = laptop.start_job(SHORT);
    sleep(Duration::from_secs(2)).await;
    FREE.store(7000, Ordering::SeqCst);
    laptop.wait_for(job.number).await.unwrap();
    assert!(!has_said(&job, "something else is using its GPU"));
}

#[tokio::test(start_paused = true)]
async fn a_job_says_how_much_gpu_memory_it_took() {
    static FREE: AtomicU64 = AtomicU64::new(7168);
    let laptop = with_a_gpu("laptop", |_| answer(&FREE)).start_alone().await;
    let job = laptop.start_job(JOB);
    wait_until("the unit to begin", || laptop.units_begun() == 1).await;
    for free in [4096, 2048, 6144] {
        FREE.store(free, Ordering::SeqCst);
        sleep(Duration::from_secs(5)).await;
    }
    let job = laptop.wait_for(job.number).await.unwrap();
    assert!(job.has_shown(", nor more than 5 GB of the GPU's, of 6GB"), "{:?}", job.lines);
}

/// It would not even understand what the job needs.
#[tokio::test]
async fn a_machine_with_an_earlier_version_is_told_to_update() {
    let laptop = Machine::named("laptop").start().await;
    let (old, connection) = connect_to(&laptop).await;
    laptop.node.ledger.trust(old.id(), "old", None).unwrap();
    laptop.node.network.trust_has_changed();
    say(&connection, OLD_VERSION).await;
    let job = laptop.start_job(SHORT);
    wait_to_hear(&job, "its version of Mulo does not know \"gpu_memory\" yet").await;
    job.cancel();
}

/// This also works between two machines.
#[tokio::test]
async fn a_training_goes_to_the_gpu_that_is_large_enough() {
    let laptop = with_a_gpu("laptop", all_is_free).start().await;
    let pc = Machine { gpu_memory: Some(Size::gigabytes(16)), ..with_a_gpu("pc", all_is_free) };
    let pc = Machine { ask_gpu: Some(|_| Ok("16000 MiB".into())), ..pc }.start().await;
    introduce(&laptop, &pc).await;
    let limits = "gpu = \"required\"\ngpu_memory = \"12GB\"";
    laptop.submit(Job { limits, ..SHORT }).await.unwrap();
    assert_eq!((laptop.units_begun(), pc.units_begun()), (0, 1));
}

/// Otherwise it would wait there for the end of a game, next to a machine that is free.
#[tokio::test]
async fn a_training_goes_elsewhere_while_a_gpu_is_full() {
    let laptop = with_a_gpu("laptop", all_is_free).start().await;
    let ask: fn(&str) -> Result<String> = |_| Ok("3000 MiB".into());
    let pc = Machine { speed: 100.0, ..with_a_gpu("pc", ask) }.start().await;
    introduce(&laptop, &pc).await;
    let manifest = laptop.write_manifest(SHORT);
    let ask = Request::ShowCandidates { manifest, units: None, first: false };
    let shown = laptop.command(ask).await.unwrap();
    assert!(shown.contains("something else is using its GPU"), "{shown}");
    assert!(shown.contains("Mulo would choose laptop now"), "{shown}");
    laptop.submit(SHORT).await.unwrap();
    assert_eq!((laptop.units_begun(), pc.units_begun()), (1, 0));
}
