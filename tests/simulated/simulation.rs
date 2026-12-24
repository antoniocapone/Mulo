//! Builds nodes that pretend to compute, and jobs for them to run.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mulo::node::Node;
use mulo::progress::Progress;
use mulo::quantity::{Size, TimeSpan};
use mulo::runner::fake::{Behaviour, FakeRunner, STATE, distance_from_target, read_weights};
use mulo::scheduler::run_job;
use mulo::settings::Settings;
use mulo::store::Store;
use tempfile::TempDir;

/// Steps of the fake training that a simulated machine does in a second.
const SPEED: f64 = 2000.0;

pub struct SimulatedNode {
    pub node: Arc<Node>,
    folder: TempDir,
}

/// What a job is about, in the words of the manifest.
pub struct Job<'a> {
    pub run: &'a str,
    pub work: &'a str,
    pub limits: &'a str,
}

impl SimulatedNode {
    pub fn start(name: &str) -> SimulatedNode {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::open(folder.path().join("files"), Size::gigabytes(1)).unwrap();
        let store = Arc::new(store);
        let runner = FakeRunner {
            store: store.clone(),
            behaviour: Behaviour::Honest,
            kind: "simulated".into(),
            speed: SPEED,
        };
        let settings = Settings {
            name: name.into(),
            cpus: 4,
            memory: Size::gigabytes(16),
            gpu: false,
            longest_unit: TimeSpan::minutes(60),
            cache: Size::gigabytes(1),
            images: BTreeMap::new(),
        };
        let key = iroh::SecretKey::generate();
        SimulatedNode { node: Node::assemble(key, settings, store, Arc::new(runner)), folder }
    }

    /// Runs a job sent by this node. Returns the folder with its results, or
    /// why it failed.
    pub async fn submit(&self, job: Job<'_>) -> Result<PathBuf, String> {
        let folder = tempfile::tempdir_in(&self.folder).unwrap().keep();
        fs::create_dir(folder.join("code")).unwrap();
        fs::write(folder.join("code/script"), "the fake runner ignores this").unwrap();
        let Job { run, work, limits } = job;
        let manifest = format!(
            "[job]\nname = \"job\"\nimage = \"fake\"\ncode = \"code\"\nrun = {run}\n\
             [work]\n{work}\n[limits]\n{limits}\n"
        );
        fs::write(folder.join("job.toml"), manifest).unwrap();

        let results = folder.join("results");
        let (progress, _lines) = Progress::new();
        run_job(self.node.clone(), &folder.join("job.toml"), &results, progress)
            .await
            .map_err(|error| format!("{error:#}"))?;
        Ok(results)
    }
}

/// How far the state at the end of a training is from a perfect one.
pub fn remaining_error(results: &Path) -> f32 {
    let state = fs::read(results.join("state").join(STATE)).unwrap();
    distance_from_target(&read_weights(&state).unwrap())
}
