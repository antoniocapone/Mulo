//! Results that a broken disk, or a careless program, has damaged before they
//! were sent. So they arrive just as they left, and nothing seems to be wrong.

use std::fs;

use mulo::compare::agree;
use mulo::job::UnitFile;
use mulo::metrics;
use mulo::quantity::Size;
use mulo::reduce::{Outline, average, find_misfits};
use mulo::results;
use mulo::runner::fake::{STATE, read_weights};
use mulo::store::Store;
use safetensors::{Dtype, tensor::TensorView};

use crate::damage::Damage;
use crate::saboteurs::{File, finish_with, laptop_with_a_saboteur};
use crate::simulation::{Job, Machine};

/// So many damaged files of each kind.
const CASES: u64 = 1000;

const TRAINING: Job = Job {
    run: r#"["measure", "20"]"#,
    work: "kind = \"rounds\"\nrounds = 2\nunits = 4\nstate = \"state.safetensors\"\n\
           best = \"lowest loss\"",
    limits: "cpus = 1",
    verify: "",
};

/// The files that a unit may give back, and one more of each other kind.
fn good_files() -> Vec<File> {
    let numbers = [0.5_f32, 1.0, -2.0, 3.25].map(f32::to_le_bytes).concat();
    let array = {
        let description = "{'descr': '<f4', 'fortran_order': False, 'shape': (4,), }\n";
        let length = (description.len() as u16).to_le_bytes();
        [b"\x93NUMPY\x01\x00", &length[..], description.as_bytes(), &numbers].concat()
    };
    let mut picture = Vec::new();
    let mut encoder = png::Encoder::new(&mut picture, 4, 4);
    encoder.set_color(png::ColorType::Grayscale);
    encoder.write_header().unwrap().write_image_data(&[7; 16]).unwrap();
    [
        (STATE, state(1.0)),
        ("metrics.json", br#"{"loss": 0.5, "best": true, "note": "fine"}"#.to_vec()),
        ("deep/answers.csv", b"name,score\ncat,0.5\ndog,0.25\n".to_vec()),
        ("array.npy", array),
        ("picture.png", picture),
    ]
    .map(|(name, content)| (name.to_owned(), content))
    .to_vec()
}

/// The state of a network with some weights, and a number of steps.
fn state(weight: f32) -> Vec<u8> {
    let (weights, steps) = ([weight; 32].map(f32::to_le_bytes).concat(), 7_i64.to_le_bytes());
    let weights = TensorView::new(Dtype::F32, vec![32], &weights).unwrap();
    let steps = TensorView::new(Dtype::I64, vec![], &steps).unwrap();
    safetensors::serialize([("weights", weights), ("steps", steps)], None).unwrap()
}

fn spoil(damage: &mut Damage, files: &mut Vec<File>) {
    for _ in 0..1 + damage.one_of(2) {
        let place = damage.one_of(files.len());
        match damage.one_of(8) {
            0 => drop(files.remove(place)),
            1 => files.push(files[place].clone()),
            2 => files[place].0 = damage.absurd_text(&files[place].0),
            _ => damage.spoil_bytes(&mut files[place].1),
        }
    }
}

/// Runs a job a few times, together with a machine that damages everything.
async fn run_with_damaged_results(job: Job<'_>) {
    let mut cases = 0..;
    let end = move |store: &Store| {
        let mut files = good_files();
        spoil(&mut Damage::new(cases.next().unwrap()), &mut files);
        finish_with(&files, store)
    };
    let (laptop, _saboteur) = laptop_with_a_saboteur(end).await;
    for _ in 0..8 {
        let job = laptop.submit(job).await.expect("one machine cannot stop the job of another");
        assert!(job.has_shown("friend"), "it did nothing: {:?}", job.lines);
        if let Ok(state) = fs::read(job.results.join("state").join(STATE)) {
            assert_eq!(read_weights(&state).unwrap().len(), 32);
        }
    }
}

#[tokio::test]
async fn damaged_results_never_stop_a_job() {
    let checked = Job { verify: "check = [\"check\", \"0\"]", ..TRAINING };
    let compared = Job {
        run: r#"["infer", "20"]"#,
        work: "kind = \"map\"\nunits = 6",
        verify: "tolerance = 0.01\nreplicate = 1.0",
        ..TRAINING
    };
    tokio::join!(
        run_with_damaged_results(TRAINING),
        run_with_damaged_results(checked),
        run_with_damaged_results(compared),
    );
}

#[test]
fn the_states_that_are_left_can_always_be_averaged() {
    let someone = || iroh::SecretKey::generate().public();
    let (us, others) = (someone(), [someone(), someone()]);
    for case in 0..CASES {
        let mut damage = Damage::new(case);
        let mut states: Vec<Vec<u8>> = (0..5).map(|unit| state(unit as f32)).collect();
        for state in &mut states {
            if damage.happens(0.5) {
                damage.spoil_bytes(state);
            }
        }
        states.retain(|state| Outline::of(state).is_ok());
        let workers = states.iter().map(|_| if damage.happens(0.2) { us } else { others[0] });
        let outlines: Vec<_> =
            workers.zip(&states).map(|(who, state)| (who, Outline::of(state).unwrap())).collect();
        for (unit, _) in find_misfits(&outlines, us).into_iter().rev() {
            states.remove(unit as usize);
        }
        if !states.is_empty() {
            let average = average(&states).unwrap_or_else(|error| panic!("case {case}: {error:#}"));
            assert_eq!(Outline::of(&average).unwrap(), Outline::of(&states[0]).unwrap());
        }
    }
}

#[test]
fn damaged_files_can_be_compared_and_the_order_does_not_matter() {
    let folder = tempfile::tempdir().unwrap();
    let store = Store::open(folder.path().into(), Size::gigabytes(1)).unwrap();
    let keep = |path: &str, content: &[u8]| {
        let (hash, size) = store.add(content).unwrap();
        [UnitFile { path: path.into(), hash, size }]
    };
    for (path, good) in good_files() {
        let right = keep(&path, &good);
        assert!(agree(&right, &right, Some(0.01), &store).unwrap(), "{path}");
        for case in 0..CASES {
            let mut content = good.clone();
            Damage::new(case).spoil_bytes(&mut content);
            let damaged = keep(&path, &content);
            let agree = |one, other| agree(one, other, Some(0.01), &store).unwrap();
            let same = agree(&right, &damaged);
            assert_eq!(agree(&damaged, &right), same, "case {case} of {path}");
            // It may be refused or not, but the program goes on.
            let _ = results::refuse_hidden_code(&damaged, &store);
        }
    }
}

#[tokio::test]
async fn damaged_metrics_can_be_shown() {
    let laptop = Machine::named("laptop").start().await;
    let job = laptop.start_job(TRAINING);
    laptop.wait_for(job.number).await.unwrap();
    let (file, jobs) = (job.results.join("round-0/unit-0/metrics.json"), [job.clone()]);
    let good = fs::read(&file).unwrap();
    for case in 0..CASES {
        let mut content = good.clone();
        Damage::new(case).spoil_bytes(&mut content);
        fs::write(&file, content).unwrap();
        let table = metrics::read(&jobs);
        assert!(table.rows.len() >= 7, "case {case}: the other units are missing");
        for line in metrics::describe(&table) {
            assert!(!line.contains(char::is_control), "case {case}: {line:?}");
        }
        let average = metrics::average(&job, 0, "loss");
        assert!(average.is_err() || average.unwrap().is_finite(), "case {case}");
    }
}
