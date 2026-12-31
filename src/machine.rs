//! What this computer has: processors, memory and possibly a GPU or a battery.

use std::fmt;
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
    /// The GPU, or why there is none to lend.
    pub gpu: Result<Gpu>,
    /// Whether it can run without being plugged in.
    pub has_battery: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Gpu {
    /// Such as `NVIDIA GeForce RTX 3060`.
    pub name: String,
    /// The version of its driver.
    pub driver: String,
    /// Missing if it has none of its own.
    pub memory: Option<Size>,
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
            memory: memory("MemTotal").unwrap_or(Size::gigabytes(4)),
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

impl fmt::Display for Gpu {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        write!(formatter, "{}", self.name)?;
        self.memory.map_or(Ok(()), |memory| write!(formatter, ", {}", memory.in_words()))
    }
}

/// How much memory the computer has, in one of the ways in which Linux counts
/// it: for example `MemTotal`, or `MemAvailable` for what is free.
pub fn memory(which: &str) -> Option<Size> {
    let kilobytes = value_in("/proc/meminfo", which)?;
    kilobytes.to_uppercase().parse().ok()
}

fn find_gpu() -> Result<Gpu> {
    let answer = ask_gpu("driver_version,memory.total,name").context("no NVIDIA GPU found")?;
    let gpu = read_gpu(&answer).context("nvidia-smi gave a strange answer")?;

    let toolkit = output_of("nvidia-ctk", &["--version"])
        .context("containers cannot use the GPU: install nvidia-container-toolkit")?;
    let version = first_version_in(&toolkit).context("cannot tell the toolkit's version")?;
    ensure!(
        version >= SAFE_TOOLKIT,
        "nvidia-container-toolkit is too old to lend the GPU safely: update it to 1.17.8 or newer"
    );
    Ok(gpu)
}

/// Reads an answer such as `580.95.05, 12288 MiB, NVIDIA GeForce RTX 3060`.
fn read_gpu(answer: &str) -> Option<Gpu> {
    let mut parts = answer.splitn(3, ", ");
    let (driver, memory, name) = (parts.next()?, parts.next()?, parts.next()?);
    // A GPU that shares the memory of the computer says `[N/A]`.
    Some(Gpu { name: name.to_owned(), driver: driver.to_owned(), memory: read_memory(memory) })
}

/// Reads an amount such as `12288 MiB`.
pub fn read_memory(answer: &str) -> Option<Size> {
    let megabytes: u32 = answer.trim().strip_suffix(" MiB")?.parse().ok()?;
    Some(Size(u64::from(megabytes) << 20))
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
    fn a_gpu_is_known_by_its_name_and_its_memory() {
        let gpu = read_gpu("580.95.05, 12288 MiB, NVIDIA GeForce RTX 3060").unwrap();
        assert_eq!(gpu.to_string(), "NVIDIA GeForce RTX 3060, 12 GB");
        assert_eq!(gpu.driver, "580.95.05");
        let gpu = read_gpu("580.95.05, [N/A], NVIDIA GH200, or a similar one").unwrap();
        assert_eq!(gpu.to_string(), "NVIDIA GH200, or a similar one");
        assert_eq!(read_gpu("something else"), None);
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
