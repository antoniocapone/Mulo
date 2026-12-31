//! How busy this machine is now: its processor, its memory, its GPU, and the
//! units that run here.
//!
//! Measuring is not free, because it keeps a GPU awake that could save energy.
//! So this only happens when somebody wants to know.

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tokio::task::spawn_blocking;
use tokio::time::{Instant, sleep, timeout};

use crate::machine;
use crate::quantity::Size;

/// What was measured is still true for so long.
const GOOD_FOR: Duration = Duration::from_secs(2);
/// How long to look at the processor.
const A_MOMENT: Duration = Duration::from_millis(300);
/// The driver of a GPU that nobody uses may first have to wake it.
const PATIENCE: Duration = Duration::from_secs(4);

/// How busy a machine is. Whatever nobody could find out is missing.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Load {
    /// How much of the processor is in use, from 0 to 100.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub processor: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub free_memory: Option<Size>,
    /// How much of the GPU is in use, from 0 to 100.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub free_gpu_memory: Option<Size>,
    /// How hot the GPU is, in degrees Celsius.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub units: Option<Units>,
}

/// How many units a machine has at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Units {
    pub running: u32,
    /// Those that wait for their turn.
    pub waiting: u32,
}

/// What an owner can hide from others about how busy the machine is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Detail {
    /// How much of the processor is in use
    Processor,
    /// How much memory is free
    Memory,
    /// How much of the GPU is in use, and how much of its memory is free
    Gpu,
    /// How hot the GPU is
    Temperature,
    /// How many work units run here, and how many wait
    Units,
}

impl fmt::Display for Detail {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        let word = self.to_possible_value().expect("each detail has a word");
        write!(formatter, "{}", word.get_name())
    }
}

impl Load {
    pub fn without(mut self, hidden: &BTreeSet<Detail>) -> Load {
        for detail in hidden {
            match detail {
                Detail::Processor => self.processor = None,
                Detail::Memory => self.free_memory = None,
                Detail::Gpu => (self.gpu, self.free_gpu_memory) = (None, None),
                Detail::Temperature => self.temperature = None,
                Detail::Units => self.units = None,
            }
        }
        self
    }
}

/// Asks the driver of a GPU for something, as `machine::ask_gpu` does.
pub type AskGpu = fn(&str) -> Result<String>;

/// Measures this machine whenever somebody wants to know how it is.
#[derive(Clone)]
pub struct Gauges {
    /// Missing if there is no GPU to lend.
    ask_gpu: Option<AskGpu>,
    /// Several machines may ask at the same moment, so what was just measured is
    /// for all of them.
    latest: Arc<Mutex<Option<(Instant, Load)>>>,
}

impl Gauges {
    pub fn new(ask_gpu: Option<AskGpu>) -> Gauges {
        Gauges { ask_gpu, latest: Arc::default() }
    }

    /// How busy the machine is now, but for the units, which only the queue knows.
    pub async fn read(&self) -> Load {
        let (ask_gpu, latest) = (self.ask_gpu, self.latest.clone());
        // If the driver hangs, this task waits for it alone, and no others are
        // asked in the meantime. Otherwise they would pile up.
        let measuring = tokio::spawn(async move {
            let mut latest = latest.lock().await;
            match &*latest {
                Some((time, load)) if time.elapsed() < GOOD_FOR => load.clone(),
                _ => {
                    let load = measure(ask_gpu).await;
                    *latest = Some((Instant::now(), load.clone()));
                    load
                }
            }
        });
        timeout(PATIENCE, measuring).await.map(Result::unwrap_or_default).unwrap_or_default()
    }

    /// How much memory of the GPU is free at this very moment, if anybody can tell.
    pub async fn free_gpu_memory(&self) -> Option<Size> {
        let ask_gpu = self.ask_gpu?;
        let asking = spawn_blocking(move || machine::read_memory(&ask_gpu("memory.free").ok()?));
        timeout(PATIENCE, asking).await.ok()?.ok()?
    }
}

async fn measure(ask_gpu: Option<AskGpu>) -> Load {
    let ask =
        move || Some(read_gpu(&ask_gpu?("utilization.gpu,memory.free,temperature.gpu").ok()?));
    let (processor, gpu) = tokio::join!(processor_in_use(), spawn_blocking(ask));
    let (gpu, free_gpu_memory, temperature) = gpu.ok().flatten().unwrap_or_default();
    let free_memory = machine::memory("MemAvailable");
    Load { processor, free_memory, gpu, free_gpu_memory, temperature, units: None }
}

/// Reads an answer such as `97 %, 4096 MiB, 71`. Not all GPUs know all of this:
/// in place of a number they say, for example, `[N/A]`.
fn read_gpu(answer: &str) -> (Option<u32>, Option<Size>, Option<u32>) {
    let mut numbers = answer.split(',').map(|part| part.split_whitespace().next()?.parse().ok());
    let mut next = || numbers.next().flatten();
    let (in_use, megabytes, degrees) = (next(), next(), next());
    (in_use, megabytes.map(|count| Size(u64::from(count) << 20)), degrees)
}

/// Linux only says how long the processor has worked since the computer has
/// started. What it does now is the difference between two moments.
async fn processor_in_use() -> Option<u32> {
    let look = || ProcessorTime::read(&fs::read_to_string("/proc/stat").ok()?);
    let before = look()?;
    sleep(A_MOMENT).await;
    look()?.percentage_since(&before)
}

/// How long the processor has worked, and how long it could have, in a unit that
/// does not matter.
struct ProcessorTime {
    worked: u64,
    all: u64,
}

impl ProcessorTime {
    /// Reads the first line of `/proc/stat`, such as `cpu  700 0 200 9000 100 0 0 0`.
    fn read(text: &str) -> Option<ProcessorTime> {
        let words = text.lines().next()?.split_whitespace().skip(1);
        // The time of virtual computers comes after these, but is counted here too.
        let times: Vec<u64> = words.take(8).map_while(|word| word.parse().ok()).collect();
        let (doing_nothing, waiting_for_disks) = (times.get(3)?, times.get(4)?);
        let all = times.iter().sum();
        Some(ProcessorTime { worked: all - doing_nothing - waiting_for_disks, all })
    }

    fn percentage_since(&self, before: &ProcessorTime) -> Option<u32> {
        let (worked, all) =
            (self.worked.checked_sub(before.worked)?, self.all.checked_sub(before.all)?);
        (all > 0).then(|| (100.0 * worked as f64 / all as f64).round() as u32)
    }
}

#[cfg(test)]
mod tests {
    use anyhow::bail;

    use super::*;

    #[test]
    fn a_gpu_that_does_not_say_everything_is_described_all_the_same() {
        let memory = Size::gigabytes(4);
        assert_eq!(read_gpu("97 %, 4096 MiB, 71"), (Some(97), Some(memory), Some(71)));
        assert_eq!(read_gpu("0 %, [N/A], 38"), (Some(0), None, Some(38)));
        assert_eq!(read_gpu("[Not Supported], 4096 MiB, [N/A]"), (None, Some(memory), None));
        for nonsense in ["", "ERROR", "-5 %, -1 MiB, -40"] {
            assert_eq!(read_gpu(nonsense), (None, None, None), "{nonsense:?}");
        }
    }

    #[test]
    fn only_what_the_processor_does_now_counts() {
        let read = |text| ProcessorTime::read(text).unwrap();
        // It has worked for years, and then for a quarter of a moment.
        let before = read("cpu  700000 0 200000 9000 100 0 0 0 0 0\ncpu0 1 2 3 4 5 6 7 8");
        let after = read("cpu  700020 0 200005 9070 105 0 0 0 0 0\ncpu0 1 2 3 4 5 6 7 8");
        assert_eq!(after.percentage_since(&before), Some(25));
        assert_eq!(after.percentage_since(&after), None, "no time has passed");
        assert_eq!(before.percentage_since(&after), None, "time goes only forward");
        assert!(ProcessorTime::read("").is_none());
    }

    #[tokio::test]
    async fn this_machine_knows_how_busy_it_is() {
        let load = Gauges::new(None).read().await;
        assert!(load.processor.unwrap() <= 100 && load.free_memory.unwrap() > Size(0), "{load:?}");
        assert_eq!((load.gpu, load.free_gpu_memory, load.temperature), (None, None, None));
    }

    #[tokio::test]
    async fn a_driver_that_fails_does_not_hide_the_rest() {
        let load = Gauges::new(Some(|_| bail!("the driver has crashed"))).read().await;
        assert!(load.gpu.is_none() && load.processor.is_some(), "{load:?}");
    }
}
