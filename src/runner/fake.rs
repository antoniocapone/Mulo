//! Pretends to run work units, for tests that need neither Docker nor PyTorch.
//!
//! Its training moves a few numbers towards a hidden target. It behaves like a
//! real one where it matters: a round continues from the previous one, more
//! steps give a better result, and different kinds of machine disagree.
//!
//! These are the programs:
//! - `train STEPS`
//! - `measure STEPS`, which does the same, and says how good the result is
//! - `draw STEPS`, which does the same, and shows how far it is with a bar in colour
//! - `shout LINES`, which prints so many lines at once
//! - `diverge ROUND`, which goes wrong at that round, as real trainings may do
//! - `infer STEPS`
//! - `guess STEPS`, which never gives the same result twice
//! - `stumble UNIT`, which fails at that unit
//! - `list STEPS`, which tells what it finds in `/in`
//! - `check 0`, for the results of `train`
//!
//! A library may follow, as in `train 9 timm`: without it the program fails,
//! like a script that cannot import it. Each step seems to need 1 MB of memory.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};
use safetensors::{Dtype, SafeTensors, tensor::TensorView};
use tokio::sync::mpsc;

use crate::job::{Needs, Program, UnitFile, WorkUnit};
use crate::libraries::{FOLDER, name_in};
use crate::machine::Device;
use crate::quantity::Size;
use crate::runner::{MachineInfo, Outcome, Runner, Took};
use crate::screen::{Screen, Writer};
use crate::store::{FileHash, Store};

/// The result that holds the state of the fake training.
pub const STATE: &str = "state.safetensors";
/// The only library that nobody can get.
pub const UNKNOWN_LIBRARY: &str = "no-such-library";
const WEIGHTS: usize = 32;
const STEPS_BEFORE_DIVERGING: u32 = 100;
/// How many times a bar changes before it is full.
const WIDTH_OF_THE_BAR: u32 = 20;
const ANSWERS: u32 = 10;

/// What a worker does with the units it receives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Behaviour {
    Honest,
    /// Sends random numbers without training.
    InventsTheResult,
    /// Sends back the state it received.
    SkipsTheWork,
    /// Stops after half of the steps.
    DoesHalfTheWork,
    /// Trains, and then spoils the result a little.
    AddsNoise,
    /// Does all the work, but says that its machine is ten times faster.
    ExaggeratesItsSpeed,
    /// Sends random numbers from this round on.
    HonestUntil(u32),
    /// Cannot do this round, nor those after it.
    BreaksDownAt(u32),
}

pub struct FakeRunner {
    pub store: Arc<Store>,
    pub behaviour: Behaviour,
    pub kind: String,
    pub python: String,
    /// A step of the fake training is worth one credit.
    pub speed: f64,
    /// How many units it has begun so far.
    pub begun: AtomicU32,
}

#[async_trait]
impl Runner for FakeRunner {
    async fn run(&self, unit: &WorkUnit, _device: Device, screen: &Screen) -> Result<Outcome> {
        let program = unit.run.first().context("no program to run")?;
        let steps = unit.run.get(1).map_or(Ok(0), |steps| steps.parse::<u32>())?;
        let limits = &unit.needs.limits;
        self.begun.fetch_add(1, Ordering::Relaxed);
        let is_broken =
            matches!(self.behaviour, Behaviour::BreaksDownAt(round) if unit.round >= round);
        ensure!(!is_broken, "the disk is broken");
        let mut writer = Writer::on(screen.clone());
        writer.write(format!("{program}: {steps} steps\n").as_bytes());
        if let Some(library) = unit.run.get(2)
            && !self.has_library(unit, library)
        {
            return Ok(Outcome::failed(format!("there is no library {library}")));
        }

        let time_needed = match program.as_str() {
            "shout" => Duration::ZERO,
            _ => Duration::from_secs_f64(f64::from(steps) / self.speed),
        };
        if time_needed > limits.timeout.as_duration() {
            tokio::time::sleep(limits.timeout.as_duration()).await;
            return Ok(Outcome::failed(format!("it took over {}", limits.timeout)));
        }
        match program.as_str() {
            "draw" => draw_a_bar(time_needed, &mut writer).await,
            "shout" => {
                (0..steps).for_each(|line| writer.write(format!("line {line}\n").as_bytes()))
            }
            _ => tokio::time::sleep(time_needed).await,
        }

        let result = match program.as_str() {
            "train" | "measure" | "draw" => Ok((STATE, self.train(unit, steps)?)),
            "diverge" => Ok((STATE, self.train(unit, STEPS_BEFORE_DIVERGING)?)),
            "stumble" if unit.unit == steps => Err("it has stumbled".into()),
            "infer" | "stumble" | "shout" => Ok(("answers.json", self.infer(unit)?)),
            "guess" => Ok(("answers.json", rand::random::<u64>().to_string().into_bytes())),
            "list" => Ok(("inputs.json", list(&unit.files)?)),
            "check" => self.check(unit)?.map(|()| ("verdict.json", b"{}".to_vec())),
            _ => Err(format!("there is no program \"{program}\"")),
        };
        let (name, content) = match result {
            Ok(result) => result,
            Err(reason) => return Ok(Outcome::failed(reason)),
        };
        let mut results = vec![self.keep(name, &content)?];
        match program.as_str() {
            // This is how Python writes such a number, although JSON does not have it.
            "diverge" if unit.round >= steps => {
                results.push(self.keep("metrics.json", br#"{"loss": NaN}"#)?);
            }
            "diverge" | "measure" => {
                results.push(self.keep("metrics.json", &measure(&content)?)?);
            }
            _ => {}
        }
        let memory = Some(Size(u64::from(steps) << 20));
        let took = Took { seconds: time_needed.as_secs_f64(), memory, gpu_memory: None };
        Ok(Outcome::Finished { results, took })
    }

    fn describe(&self, needs: &Needs, device: Device) -> Result<MachineInfo> {
        if let Some(libraries) = &needs.libraries {
            libraries.check_python(Some(&self.python))?;
        }
        let is_honest = self.behaviour != Behaviour::ExaggeratesItsSpeed;
        let speed = if is_honest { self.speed } else { 10.0 * self.speed };
        Ok(MachineInfo { device, kind: self.kind.clone(), speed })
    }

    /// Makes up a file for each library. Unless the job says otherwise, the
    /// version of all of them is 1.0.
    async fn get_libraries(
        &self,
        job: &Program,
        output: mpsc::Sender<String>,
    ) -> Result<Vec<UnitFile>> {
        let mut files = Vec::new();
        for library in &job.libraries {
            let name = name_in(library)?.to_string();
            ensure!(name != UNKNOWN_LIBRARY, "nobody knows {name}");
            output.send(format!("Downloading {name}")).await?;
            let (path, content) = self.library(job, &name);
            let (hash, size) = self.store.add(content.as_bytes())?;
            files.push(UnitFile { path, hash, size });
        }
        Ok(files)
    }

    /// Like the real one, it can only look into an image that it has.
    fn libraries_at_hand(&self, job: &Program) -> Option<Vec<UnitFile>> {
        if job.image != "fake" {
            return None;
        }
        let find = |library: &String| {
            let (path, content) = self.library(job, &name_in(library).ok()?.to_string());
            let (hash, size) = (FileHash::of(content.as_bytes()), content.len() as u64);
            Some(UnitFile { path, hash, size }).filter(|file| self.store.has(file))
        };
        job.libraries.iter().map(find).collect()
    }

    async fn stop_everything(&self) -> Result<()> {
        Ok(())
    }
}

impl FakeRunner {
    /// The only file of a library, and what it says.
    fn library(&self, job: &Program, name: &str) -> (String, String) {
        let start = format!("{name}==");
        let version = job.versions.iter().find_map(|wanted| wanted.strip_prefix(&start));
        let folder = format!("{name}-{}.dist-info", version.unwrap_or("1.0"));
        (format!("{FOLDER}{}/{folder}/METADATA", self.python), folder)
    }

    fn keep(&self, name: &str, content: &[u8]) -> Result<UnitFile> {
        let (hash, size) = self.store.add(content)?;
        Ok(UnitFile { path: name.into(), hash, size })
    }

    /// Looks for a library where Python would.
    fn has_library(&self, unit: &WorkUnit, name: &str) -> bool {
        let place = format!("{FOLDER}{}/{name}-", self.python);
        unit.files.iter().any(|file| file.path.starts_with(&place))
    }

    fn train(&self, unit: &WorkUnit, steps: u32) -> Result<Vec<u8>> {
        let start =
            read_state(&self.store, &unit.files, "in/state/")?.unwrap_or(vec![0.0; WEIGHTS]);
        let mut weights = start.clone();
        let behaviour = match self.behaviour {
            Behaviour::HonestUntil(round) if unit.round >= round => Behaviour::InventsTheResult,
            other => other,
        };
        let steps = if behaviour == Behaviour::DoesHalfTheWork { steps / 2 } else { steps };

        let mut noise = random(&format!("{} {} {}", unit.seed, unit.round, unit.unit));
        let target = target();
        for _ in 0..steps {
            for (weight, target) in weights.iter_mut().zip(&target) {
                *weight += 0.02 * (target - *weight) + noise.random_range(-0.003..0.003);
            }
        }
        let mut rounding = random(&self.kind);
        weights.iter_mut().for_each(|weight| *weight += rounding.random_range(-0.01..0.01));

        match behaviour {
            Behaviour::SkipsTheWork => weights = start,
            Behaviour::InventsTheResult => {
                weights.fill_with(|| rand::rng().random_range(-1.0..1.0));
            }
            Behaviour::AddsNoise => {
                weights.iter_mut().for_each(|w| *w += rand::rng().random_range(-0.05..0.05));
            }
            _ => {}
        }
        write_state(&weights)
    }

    /// The answers are 0, 1, 2 and so on across the units. They differ a little
    /// between kinds of machine, as in real inference.
    fn infer(&self, unit: &WorkUnit) -> Result<Vec<u8>> {
        let mut rounding = random(&self.kind);
        let mut answer = |number: u32| {
            let right = f64::from(unit.unit) * f64::from(ANSWERS) + f64::from(number);
            let right = right * (1.0 + rounding.random_range(-1e-6..1e-6));
            match self.behaviour {
                Behaviour::DoesHalfTheWork if number < ANSWERS / 2 => right,
                Behaviour::DoesHalfTheWork | Behaviour::SkipsTheWork => 0.0,
                Behaviour::InventsTheResult => rand::rng().random_range(0.0..100.0),
                Behaviour::AddsNoise => right * (1.0 + rand::rng().random_range(-0.1..0.1)),
                _ => right,
            }
        };
        let answers: Vec<f64> = (0..ANSWERS).map(&mut answer).collect();
        Ok(serde_json::to_vec(&HashMap::from([("answers", answers)]))?)
    }

    /// Accepts a trained state if it is better than the one it started from.
    fn check(&self, unit: &WorkUnit) -> Result<Result<(), String>> {
        let files = &unit.files;
        let before = read_state(&self.store, files, "in/state/")?.unwrap_or(vec![0.0; WEIGHTS]);
        // A script that cannot read the result fails, and so it refuses it.
        let Ok(Some(after)) = read_state(&self.store, files, "in/result/") else {
            return Ok(Err("there is no network in the result".into()));
        };
        let has_helped = distance_from_target(&after) < distance_from_target(&before);
        Ok(has_helped.then_some(()).ok_or("training did not help".into()))
    }
}

/// Shows for this long how a bar gets full, like the libraries that many scripts use.
async fn draw_a_bar(time: Duration, writer: &mut Writer) {
    for full in 0..=WIDTH_OF_THE_BAR {
        let (percent, bar) = (full * 100 / WIDTH_OF_THE_BAR, "#".repeat(full as usize));
        let bar = format!("\r{percent:3}%|\x1b[32m{bar:<20}\x1b[0m|");
        writer.write_error(bar.as_bytes());
        tokio::time::sleep(time / (WIDTH_OF_THE_BAR + 1)).await;
    }
    writer.write_error(b"\n");
}

/// Says how good a trained state is, as a real script may do.
fn measure(state: &[u8]) -> Result<Vec<u8>> {
    let loss = distance_from_target(&read_weights(state)?);
    Ok(serde_json::to_vec(&HashMap::from([("loss", loss)]))?)
}

/// Where the unit finds its inputs.
fn list(files: &[UnitFile]) -> Result<Vec<u8>> {
    let paths = files.iter().map(|file| file.path.as_str());
    let inputs: Vec<&str> = paths.filter(|path| path.starts_with("in/")).collect();
    Ok(serde_json::to_vec(&inputs)?)
}

/// The numbers that the fake training looks for.
fn target() -> Vec<f32> {
    let mut random = random("target");
    (0..WEIGHTS).map(|_| random.random_range(-1.0..1.0)).collect()
}

/// How good a trained state is: 0 is perfect.
pub fn distance_from_target(weights: &[f32]) -> f32 {
    let squares = weights.iter().zip(target()).map(|(weight, target)| (weight - target).powi(2));
    squares.sum::<f32>().sqrt()
}

/// The same text always gives the same random numbers.
fn random(text: &str) -> StdRng {
    StdRng::from_seed(*blake3::hash(text.as_bytes()).as_bytes())
}

pub fn read_weights(content: &[u8]) -> Result<Vec<f32>> {
    let tensors = SafeTensors::deserialize(content)?;
    let numbers = tensors.tensor("weights")?.data().as_chunks::<4>().0;
    Ok(numbers.iter().map(|bytes| f32::from_le_bytes(*bytes)).collect())
}

fn read_state(store: &Store, files: &[UnitFile], folder: &str) -> Result<Option<Vec<f32>>> {
    let Some(file) = files.iter().find(|file| file.path.starts_with(folder)) else {
        return Ok(None);
    };
    read_weights(&store.read(file.hash)?).map(Some)
}

fn write_state(weights: &[f32]) -> Result<Vec<u8>> {
    let bytes: Vec<u8> = weights.iter().flat_map(|weight| weight.to_le_bytes()).collect();
    let tensor = TensorView::new(Dtype::F32, vec![weights.len()], &bytes)?;
    Ok(safetensors::serialize([("weights", tensor)], None)?)
}
