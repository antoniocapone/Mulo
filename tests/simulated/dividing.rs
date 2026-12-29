//! Jobs that send each machine only the part of the data that its units read.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use mulo::job::UnitFile;
use mulo::progress::End;
use mulo::quantity::Size;
use mulo::settings::Changes;

use crate::simulation::{Job, Machine, SimulatedNode, done_so_far, introduce, wait_until};

const PICTURES: u8 = 12;
/// In bytes. All of them together take 4.8 MB, and one part in four takes 1.2.
const PICTURE: usize = 400_000;
/// Each unit takes a whole machine for a twentieth of a second.
const DIVIDED: Job = Job {
    run: r#"["list", "100"]"#,
    work: "kind = \"map\"\nunits = 4\ndivide = [\"pictures/*\"]",
    limits: "cpus = 4",
    verify: "",
};

/// Writes a job with some pictures, and a list of names that all units need.
fn write_job(laptop: &SimulatedNode, job: Job) -> PathBuf {
    let manifest = laptop.write_manifest(job);
    fs::create_dir(manifest.with_file_name("pictures")).unwrap();
    for number in 0..PICTURES {
        fs::write(picture(&manifest, number), vec![number; PICTURE]).unwrap();
    }
    fs::write(manifest.with_file_name("names.csv"), "cat, dog").unwrap();
    let inputs = "[inputs]\npictures = \"pictures\"\nnames = \"names.csv\"\n";
    let text = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, inputs.to_owned() + &text).unwrap();
    manifest
}

fn picture(manifest: &Path, number: u8) -> PathBuf {
    manifest.with_file_name("pictures").join(format!("{number}.png"))
}

/// How many of the pictures of the laptop have arrived at the pc.
fn pictures_that_arrived(pc: &SimulatedNode, laptop: &SimulatedNode, manifest: &Path) -> usize {
    let has_arrived = |number: &u8| {
        let (hash, size) = laptop.node.store.add_file(&picture(manifest, *number)).unwrap();
        pc.node.store.has(&UnitFile { path: "picture".into(), hash, size })
    };
    (0..PICTURES).filter(has_arrived).count()
}

#[tokio::test]
async fn every_picture_is_given_to_one_unit_and_what_they_share_to_all() {
    let laptop = Machine::named("laptop").start().await;
    let number = laptop.start_from(&write_job(&laptop, DIVIDED)).unwrap().number;
    let job = laptop.wait_for(number).await.unwrap();
    assert!(job.has_shown("dividing 12 items in pictures/* among 4 units"), "{:?}", job.lines);

    let mut pictures = BTreeSet::new();
    for unit in 0..4 {
        let found = fs::read(job.results.join(format!("unit-{unit}/inputs.json"))).unwrap();
        let mut found: Vec<String> = serde_json::from_slice(&found).unwrap();
        assert_eq!(found.remove(0), "in/names/names.csv");
        assert_eq!(found.len(), 3);
        pictures.extend(found);
    }
    assert_eq!(pictures.len(), PICTURES as usize);
}

/// Both are equally fast, so without care they would swap units now and then.
#[tokio::test]
async fn a_machine_receives_only_its_part_however_many_rounds_there_are() {
    let laptop = Machine { cpus: 1, ..Machine::named("laptop") }.start().await;
    let pc = Machine { kind: "pc", ..Machine::named("pc") }.start().await;
    let mac = Machine { kind: "mac", ..Machine::named("mac") }.start().await;
    introduce(&laptop, &pc).await;
    introduce(&laptop, &mac).await;
    let work = "kind = \"rounds\"\nrounds = 12\nunits = 2\nstate = \"state.safetensors\"\n\
                divide = [\"pictures/*\"]";
    let manifest = write_job(&laptop, Job { run: r#"["train", "100"]"#, work, ..DIVIDED });
    let job = laptop.start_from(&manifest).unwrap();
    let job = laptop.wait_for(job.number).await.unwrap();
    for (name, machine) in [("pc", pc), ("mac", mac)] {
        assert_eq!(job.units_started_on(name), 12, "{:?}", job.lines);
        assert_eq!(pictures_that_arrived(&machine, &laptop, &manifest), 6, "{:?}", job.lines);
    }
}

#[tokio::test]
async fn a_machine_without_room_for_all_the_data_can_work_on_a_part() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine { kind: "pc", ..Machine::named("pc") }.start().await;
    introduce(&laptop, &pc).await;
    pc.node.share(&Changes { cache: Some(Size(3 << 20)), ..Default::default() }).unwrap();
    let results = "cpus = 4\nresults = \"1MB\"";
    let everybody_gets_all = DIVIDED.work.replace("divide", "# divide");
    for (work, can_help) in [(DIVIDED.work, true), (&everybody_gets_all, false)] {
        let manifest = write_job(&laptop, Job { work, limits: results, ..DIVIDED });
        let job = laptop.start_from(&manifest).unwrap();
        let job = laptop.wait_for(job.number).await.unwrap();
        assert_eq!(job.units_started_on("pc") > 0, can_help, "{:?}", job.lines);
        assert_eq!(job.has_shown("not using pc: it has room for 3MB of files"), !can_help);
    }
}

/// It has enough processors for two units at a time, but room for one part.
#[tokio::test]
async fn a_machine_without_room_for_the_files_of_two_units_runs_them_one_by_one() {
    let laptop = Machine { cpus: 1, ..Machine::named("laptop") }.start().await;
    let pc = Machine { kind: "pc", ..Machine::named("pc") }.start().await;
    introduce(&laptop, &pc).await;
    pc.node.share(&Changes { cache: Some(Size(2 << 20)), ..Default::default() }).unwrap();
    let limits = "cpus = 2\nresults = \"1MB\"";
    let manifest = write_job(&laptop, Job { limits, run: r#"["list", "400"]"#, ..DIVIDED });
    let job = laptop.start_from(&manifest).unwrap();
    let job = laptop.wait_for(job.number).await.unwrap();
    assert_eq!(job.units_started_on("pc"), 4, "{:?}", job.lines);
    let about_room = |line: &&String| line.contains("pc has no room for the files of more units");
    assert_eq!(job.lines.iter().filter(about_room).count(), 1, "{:?}", job.lines);
    assert!(!job.has_shown("failed"), "{:?}", job.lines);
}

/// Otherwise some pictures would never be used, and nobody would notice.
#[tokio::test]
async fn what_is_done_is_of_no_use_once_there_are_other_items_to_divide() {
    let laptop = Machine::named("laptop").start().await;
    // With units this long, it does not end before it is cancelled.
    let manifest = write_job(&laptop, Job { run: r#"["list", "400"]"#, ..DIVIDED });
    let job = laptop.start_from(&manifest).unwrap();
    wait_until("the first result", || done_so_far(&job) >= 1).await;
    job.cancel();
    assert_eq!(job.progress.wait_for_the_end().await, End::Cancelled);

    let one_more = picture(&manifest, PICTURES);
    fs::write(&one_more, "a new one").unwrap();
    let error = laptop.resume(job.number).await.err().unwrap();
    assert!(error.contains("are no longer divided as before"), "{error}");

    fs::remove_file(one_more).unwrap();
    let job = laptop.resume(job.number).await.unwrap();
    assert!(job.done_before() >= 1, "{:?}", job.lines);
}
