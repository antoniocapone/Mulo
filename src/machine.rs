//! What this computer has: processors, memory and possibly a GPU or a battery.

use std::fs;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, anyhow, ensure};
use serde::{Deserialize, Serialize};

use crate::power;
use crate::quantity::Size;
use crate::windows;

/// The part of a machine that does the calculations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Device {
    Cpu,
    Cuda,
}

#[derive(Debug)]
pub struct Machine {
    pub processor: String,
    pub cpus: u32,
    pub memory: Size,
    /// The GPU and the version of its driver, or why there is none to lend.
    pub gpu: Result<String>,
    /// Whether it can run without being plugged in.
    pub has_battery: bool,
}

/// Before this version, a container could take over the machine through the
/// GPU driver (CVE-2025-23266).
const SAFE_TOOLKIT: [u32; 3] = [1, 17, 8];

impl Device {
    /// The name that scripts read in `MULO_DEVICE`.
    pub fn name(self) -> &'static str {
        match self {
            Device::Cpu => "cpu",
            Device::Cuda => "cuda",
        }
    }
}

impl Machine {
    pub fn inspect() -> Machine {
        Machine {
            processor: value_in("/proc/cpuinfo", "model name").unwrap_or("unknown".into()),
            cpus: std::thread::available_parallelism().map_or(1, |count| count.get() as u32),
            memory: total_memory().unwrap_or(Size::gigabytes(4)),
            gpu: find_gpu(),
            has_battery: power::has_battery(),
        }
    }
}

/// Finds a line such as `model name : Intel Core i5` and returns its value.
fn value_in(file: &str, name: &str) -> Option<String> {
    let text = fs::read_to_string(file).ok()?;
    let line = text.lines().find(|line| line.starts_with(name))?;
    Some(line.split_once(':')?.1.trim().to_owned())
}

fn total_memory() -> Option<Size> {
    let kilobytes = value_in("/proc/meminfo", "MemTotal")?;
    kilobytes.to_uppercase().parse().ok()
}

fn find_gpu() -> Result<String> {
    let name = ask_gpu("name,driver_version").context("no NVIDIA GPU found")?;

    let toolkit = output_of("nvidia-ctk", &["--version"])
        .context("containers cannot use the GPU: install nvidia-container-toolkit")?;
    let version = first_version_in(&toolkit).context("cannot tell the toolkit's version")?;
    ensure!(
        version >= SAFE_TOOLKIT,
        "nvidia-container-toolkit is too old to lend the GPU safely: update it to 1.17.8 or newer"
    );
    Ok(name)
}

/// What the driver knows about the first GPU, such as its `name`.
pub fn ask_gpu(what: &str) -> Result<String> {
    let is_from_windows = Path::new(windows::NVIDIA_SMI).exists();
    let nvidia_smi = if is_from_windows { windows::NVIDIA_SMI } else { "nvidia-smi" };
    let query = format!("--query-gpu={what}");
    let answers = output_of(nvidia_smi, &[&query, "--format=csv,noheader"])?;
    Ok(answers.lines().next().context("nvidia-smi knows of no GPU")?.trim().to_owned())
}

fn output_of(program: &str, arguments: &[&str]) -> Result<String> {
    let output = Command::new(program).args(arguments).output();
    let output = output.map_err(|_| anyhow!("{program} is not installed"))?;
    ensure!(output.status.success(), "{program} failed");
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Finds the first text that looks like `1.17.8`.
fn first_version_in(text: &str) -> Option<[u32; 3]> {
    text.split_whitespace().find_map(|word| {
        let numbers: Vec<u32> = word.split('.').map_while(|part| part.parse().ok()).collect();
        numbers.first_chunk::<3>().copied()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_old_nvidia_toolkit_is_recognised() {
        let version = |text| first_version_in(text).unwrap();
        assert!(
            version("NVIDIA Container Toolkit CLI version 1.17.7\ncommit: 1a2b") < SAFE_TOOLKIT
        );
        assert!(version("NVIDIA Container Toolkit CLI version 1.17.8") >= SAFE_TOOLKIT);
        assert!(version("NVIDIA Container Toolkit CLI version 1.20.3") >= SAFE_TOOLKIT);
        assert_eq!(first_version_in("no version here"), None);
    }

    #[test]
    fn a_missing_program_is_reported_in_plain_words() {
        let error = output_of("no-such-program", &[]).unwrap_err();
        assert_eq!(error.to_string(), "no-such-program is not installed");
    }

    #[test]
    fn this_machine_has_processors_and_memory() {
        let machine = Machine::inspect();
        assert!(machine.cpus > 0 && machine.memory > Size::gigabytes(0));
    }
}
