//! Measures the speed of this machine by running a small training on it.
//!
//! The test is an ordinary work unit, locked down like any other. Its result
//! is remembered, so it only runs again when an image changes.

use std::collections::BTreeMap;
use std::fs;

use anyhow::{Context, Result, bail};
use tokio::sync::mpsc;
use tracing::info;

use super::Outcome;
use super::docker::{DockerRunner, Image};
use crate::job::{Limits, UnitFile, WorkUnit};
use crate::machine::Device;

const SCRIPT: &str = include_str!("speed_test.py");

impl DockerRunner {
    /// Returns billions of multiplications per second, for the whole GPU or
    /// for a single CPU.
    pub(super) async fn measure_speed(&self, image: &Image, device: Device) -> Result<f64> {
        let path = self.folder.with_file_name("speeds.json");
        let text = fs::read_to_string(&path).unwrap_or_default();
        let mut known: BTreeMap<String, f64> = serde_json::from_str(&text).unwrap_or_default();
        let name = format!("{} with {}", image.kind, image.id);
        if let Some(speed) = known.get(&name) {
            return Ok(*speed);
        }

        info!("measuring the speed of the {}, which takes a few seconds", device.name());
        let speed = self.run_speed_test(image, device).await?;
        known.insert(name, speed);
        fs::write(&path, serde_json::to_string_pretty(&known)?)?;
        Ok(speed)
    }

    async fn run_speed_test(&self, image: &Image, device: Device) -> Result<f64> {
        let (hash, size) = self.store.add(SCRIPT.as_bytes())?;
        let unit = WorkUnit {
            job: "speed-test".into(),
            unit: 0,
            units: 1,
            round: 0,
            seed: 0,
            image: String::new(),
            run: vec!["python".into(), "/job/speed_test.py".into()],
            limits: Limits { cpus: 1, ..Default::default() },
            files: [UnitFile { path: "job/speed_test.py".into(), hash, size }].into(),
        };
        let (output, _) = mpsc::channel(1);
        let results = match self.run_image(image, &unit, device, output).await? {
            Outcome::Finished { results, .. } => results,
            Outcome::Failed { reason } => bail!("the speed test failed: {reason}"),
        };
        let result = results.first().context("the speed test gave no result")?;
        let result: serde_json::Value = serde_json::from_slice(&self.store.read(result.hash)?)?;
        result["speed"].as_f64().context("the speed test gave no result")
    }
}
