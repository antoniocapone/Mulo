//! Jobs that bring libraries, also to the machines of others.

use mulo::commands::{Request, answer};
use mulo::job::UnitFile;
use mulo::settings::Changes;

use crate::simulation::{
    Job, Machine, SimulatedNode, done_so_far, introduce, unit_with, wait_until,
};

/// Every machine runs one unit at a time, for a tenth of a second each.
pub const WITH_TIMM: Job = Job {
    run: "[\"train\", \"200\", \"timm\"]\nlibraries = [\"timm==1.0.32\"]",
    work: "kind = \"map\"\nunits = 6",
    limits: "cpus = 4",
    verify: "",
};

/// Does the same as `mulo share`, and returns what the terminal would show.
async fn share(node: &SimulatedNode, changes: Changes) -> String {
    answer(&node.node, Request::Share(changes)).await.unwrap().join("\n")
}

fn allow(library: &str) -> Changes {
    Changes { allow: vec![library.parse().unwrap()], ..Default::default() }
}

#[tokio::test]
async fn a_library_goes_only_where_the_owner_has_allowed_it() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;

    let job = laptop.submit(WITH_TIMM).await.unwrap();
    assert!(job.has_shown("Downloading timm"), "{:?}", job.lines);
    assert!(job.has_shown("this job brings timm==1.0"), "{:?}", job.lines);
    let advice = "its owner has not allowed timm yet: run \"mulo share --allow timm\" there";
    assert!(job.has_shown(&format!("not using pc: {advice}")), "{:?}", job.lines);
    assert_eq!((job.units_started_on("laptop"), job.units_started_on("pc")), (6, 0));

    let shown = share(&pc, Changes::default()).await;
    assert!(shown.contains("laptop would like to bring timm"), "{shown}");
    let shown = share(&pc, allow("timm")).await;
    assert!(!shown.contains("would like") && shown.contains("timm, if a job"), "{shown}");
    let job = laptop.submit(WITH_TIMM).await.unwrap();
    assert!(job.units_started_on("pc") > 0, "{:?}", job.lines);
}

/// Whoever has allowed timm does not have to know all that it needs.
#[tokio::test]
async fn the_recipe_of_a_job_brings_the_same_versions_wherever_the_job_could_go() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;
    share(&pc, allow("timm")).await;
    let run = "[\"train\", \"200\", \"timm\"]\nlibraries = [\"timm\"]\nversions = [\"timm==1.0.31\", \
               \"needed-by-timm==2.0\"]";
    let first = laptop.start_job(Job { run, ..WITH_TIMM });
    let brought = "this job brings timm==1.0.31";
    assert!(laptop.wait_for(first.number).await.unwrap().has_shown(brought));

    let recipe = first.results.with_file_name("job.recipe").join("job.toml");
    let again = laptop.start_from(&recipe).unwrap();
    let again = laptop.wait_for(again.number).await.unwrap();
    assert!(again.has_shown(brought) && again.units_started_on("pc") > 0, "{:?}", again.lines);
}

#[tokio::test]
async fn an_owner_no_longer_hears_from_machines_that_are_not_trusted_any_more() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;
    laptop.submit(WITH_TIMM).await.unwrap();
    assert!(share(&pc, Changes::default()).await.contains("would like"));

    pc.distrust(&laptop);
    assert!(!share(&pc, Changes::default()).await.contains("would like"));
}

#[tokio::test]
async fn a_machine_with_another_python_cannot_use_the_libraries_of_a_job() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine { python: "python-4", ..Machine::named("pc") }.start().await;
    introduce(&laptop, &pc).await;
    share(&pc, allow("timm")).await;

    let job = laptop.submit(WITH_TIMM).await.unwrap();
    let reason = "the libraries of this job are for python-3, but its image has python-4";
    assert!(job.has_shown(&format!("not using pc: {reason}")), "{:?}", job.lines);
    assert_eq!((job.units_started_on("laptop"), job.units_started_on("pc")), (6, 0));
}

#[tokio::test]
async fn a_training_has_its_libraries_in_every_round_and_when_it_is_checked() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;
    share(&pc, allow("timm")).await;

    // With more steps there would be nothing left to learn after two rounds, and
    // the check would refuse the third.
    let run = WITH_TIMM.run.replace("200", "40");
    let training = Job {
        run: &run,
        work: "kind = \"rounds\"\nrounds = 3\nunits = 2\nstate = \"state.safetensors\"",
        verify: "check = [\"check\", \"0\", \"timm\"]",
        ..WITH_TIMM
    };
    let job = laptop.submit(training).await.unwrap();
    // Only what the pc did is checked, and all of it is good.
    let units = job.units_started_on("pc");
    assert!(units > 0 && job.has_shown(&format!("pc: {units} unit")), "{:?}", job.lines);
    assert_eq!(units + job.units_started_on("laptop"), 6);
}

#[tokio::test]
async fn a_job_that_goes_on_after_a_crash_has_the_libraries_that_it_had_before() {
    let laptop = Machine::named("laptop").start().await;
    let job = laptop.start_job(WITH_TIMM);
    wait_until("the first result", || done_so_far(&job) >= 1).await;

    let laptop = laptop.crash_and_start_again().await;
    let job = laptop.wait_for(job.number).await.unwrap();
    assert!(!job.has_shown("getting the libraries"), "{:?}", job.lines);
}

#[tokio::test]
async fn a_library_that_does_not_exist_is_a_mistake_that_the_job_explains() {
    let laptop = Machine::named("laptop").start().await;
    let run = "[\"infer\"]\nlibraries = [\"no-such-library\"]";
    let error = laptop.submit(Job { run, ..WITH_TIMM }).await.err().unwrap();
    assert_eq!(error, "cannot get the libraries of this job: nobody knows no-such-library");
}

#[tokio::test]
async fn nobody_brings_a_library_without_saying_so() {
    let pc = Machine::named("pc").start().await;
    let (hash, size) = pc.node.store.add(b"timm".as_slice()).unwrap();
    let path = "libraries/python-3/timm-1.0.dist-info/METADATA".into();
    let unit = unit_with(&[UnitFile { path, hash, size }]);
    let error = pc.run_for_a_stranger(&unit.needs, &unit).await.unwrap_err();
    assert!(error.contains("the unit is not the one announced"), "{error}");
}
