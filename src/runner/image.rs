//! The images that units run in, and what this node finds out about them.
//!
//! It finds out with two small programs, which run as units locked down like
//! any other. The answers are remembered, so the programs only run again when an
//! image changes.

use std::collections::BTreeMap;
use std::fs;

use anyhow::{Context, Result, bail};
use bollard::query_parameters::InspectImageOptions;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tracing::{info, warn};

use super::Outcome;
use super::docker::DockerRunner;
use crate::job::{Limits, Needs, UnitFile, WorkUnit};
use crate::machine::{Device, Machine};
use crate::quantity::Size;
use crate::screen::Screen;

/// Images with the same text in this label give the same results.
const CONTENTS_LABEL: &str = "mulo.contents";
const SPEED_TEST: &str = include_str!("speed_test.py");
/// Writes the name that Python gives to itself, so that nobody loads a compiled
/// library into the wrong one.
const PYTHON_TEST: &str = "
import json, sysconfig
with open('/out/python.json', 'w') as file:
    json.dump(sysconfig.get_config_var('SOABI'), file)
";

/// An approved image. It is remembered by its exact content, so giving its
/// name to another image later changes nothing.
pub(super) struct Image {
    pub(super) id: String,
    /// The processor and the libraries: what decides how results are rounded.
    pub(super) kind: String,
    /// Billions of multiplications per second, on the whole GPU or on one CPU.
    pub(super) speed: f64,
    /// Such as `cpython-313-x86_64-linux-gnu`. Missing if there is no Python.
    pub(super) python: Option<String>,
}

impl DockerRunner {
    pub(super) async fn find_image(
        &self,
        tag: &str,
        device: Device,
        machine: &Machine,
    ) -> Result<Image> {
        let details = self.docker.inspect_image(tag, None::<InspectImageOptions>).await?;
        let id = details.id.context("Docker did not give the image's ID")?;
        let labels = details.config.and_then(|config| config.labels).unwrap_or_default();
        let contents = labels.get(CONTENTS_LABEL).unwrap_or(&id);
        let chip = match (device, &machine.gpu) {
            (Device::Cpu, _) => machine.processor.clone(),
            (Device::Cuda, Ok(gpu)) => format!("{}, {}", gpu.name, gpu.driver),
            (Device::Cuda, Err(reason)) => bail!("{reason:#}"),
        };
        let kind = format!("{chip}, {contents}");
        let mut image = Image { id, kind, speed: 1.0, python: None };
        match self.find_out("speed", SPEED_TEST, &image, device).await {
            Ok(speed) => image.speed = speed,
            // A GPU that fails here would fail in every job.
            Err(error) if device == Device::Cuda => return Err(error),
            Err(error) => warn!("\"{tag}\" will earn little credit, because {error:#}"),
        }
        match self.find_out("Python", PYTHON_TEST, &image, device).await {
            Ok(python) => image.python = Some(python),
            Err(error) => warn!("jobs cannot bring libraries to \"{tag}\", because {error:#}"),
        }
        Ok(image)
    }

    /// Runs a small program in an image, and returns what it has written.
    async fn find_out<T: DeserializeOwned>(
        &self,
        what: &str,
        program: &str,
        image: &Image,
        device: Device,
    ) -> Result<T> {
        let path = self.folder.with_file_name("images.json");
        let text = fs::read_to_string(&path).unwrap_or_default();
        let mut known: BTreeMap<String, Value> = serde_json::from_str(&text).unwrap_or_default();
        let name = format!("{what} of {} with {}", image.kind, image.id);
        // If the file is damaged, we find it out again.
        if let Some(Ok(answer)) = known.get(&name).map(T::deserialize) {
            return Ok(answer);
        }

        info!("finding out the {what} of an image, which takes a few seconds: {}", image.kind);
        let answer = self.run_test(program, image, device).await?;
        let result = T::deserialize(&answer).context("the test gave a strange answer")?;
        known.insert(name, answer);
        fs::write(&path, serde_json::to_string_pretty(&known)?)?;
        Ok(result)
    }

    async fn run_test(&self, program: &str, image: &Image, device: Device) -> Result<Value> {
        let (hash, size) = self.store.add(program.as_bytes())?;
        let unit = WorkUnit {
            job: "test".into(),
            unit: 0,
            units: 1,
            round: 0,
            seed: 0,
            needs: Needs {
                image: String::new(),
                libraries: None,
                files: Size(size),
                limits: Limits { cpus: 1, ..Default::default() },
            },
            run: vec!["python".into(), "/job/test.py".into()],
            files: [UnitFile { path: "job/test.py".into(), hash, size }].into(),
            errand: None,
        };
        let results = match self.run_image(image, &unit, device, &Screen::default()).await? {
            Outcome::Finished { results, .. } => results,
            Outcome::Failed { reason, .. } => bail!("its test failed: {reason}"),
        };
        let answer = results.first().context("its test gave no answer")?;
        Ok(serde_json::from_slice(&self.store.read(answer.hash)?)?)
    }
}
