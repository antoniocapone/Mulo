//! Whether the GPU has enough free memory for a unit, and how much of it the unit takes.
//!
//! Nobody can keep a program from taking all the memory of a GPU, so what a job says it
//! needs is only a promise. And what is free changes all the time: our owner may be
//! playing a game. So this looks when a unit is about to start, and while it runs.

use std::convert::Infallible;
use std::time::Duration;

use anyhow::{Result, bail};
use tokio::time::{Instant, sleep};

use crate::job::Limits;
use crate::load::Gauges;
use crate::machine::Device;
use crate::net::{NodeId, WITH_GPU_MEMORY};
use crate::node::Node;
use crate::quantity::Size;
use crate::runner::Outcome;

/// The program that has just ended may still be giving its memory back.
const TIME_TO_LET_GO: Duration = Duration::from_secs(5);
const TIME_TO_LOOK_AGAIN: Duration = Duration::from_millis(500);
/// Most programs take their memory at the beginning, and keep it.
const TIME_BETWEEN_LOOKS: Duration = Duration::from_secs(5);

/// Fails if a unit with these limits would not find enough memory on the GPU now. If nobody
/// can tell, it may try.
pub async fn check(gauges: &Gauges, limits: &Limits, device: Device) -> Result<()> {
    let (Some(needed), Device::Cuda) = (limits.gpu_memory, device) else { return Ok(()) };
    let too_late = Instant::now() + TIME_TO_LET_GO;
    while gauges.free_gpu_memory().await.is_some_and(|free| free < needed) {
        if Instant::now() >= too_late {
            // Our owner may not want others to know how much is free.
            bail!("something else is using its GPU, which has less than {needed} of memory free");
        }
        sleep(TIME_TO_LOOK_AGAIN).await;
    }
    Ok(())
}

/// Why a machine with an earlier version cannot get a unit with these limits, if it has one.
/// It would not understand them.
pub async fn is_not_understood(node: &Node, worker: NodeId, limits: &Limits) -> Option<String> {
    let is_new = limits.gpu_memory.is_some() && worker != node.id;
    if !is_new || node.network.knows(worker, WITH_GPU_MEMORY).await {
        return None;
    }
    Some("its version of Mulo does not know \"gpu_memory\" yet: update it there".into())
}

/// Lets a unit run on the GPU, and finds out how much of its memory was taken meanwhile.
pub async fn watch(
    gauges: &Gauges,
    unit: impl Future<Output = Result<Outcome>>,
) -> Result<Outcome> {
    let Some(before) = gauges.free_gpu_memory().await else { return unit.await };
    let mut least = before;
    let mut outcome = tokio::select! {
        outcome = unit => outcome?,
        never = keep_the_least(gauges, &mut least) => match never {},
    };
    if let Outcome::Finished { took, .. } = &mut outcome
        && least < before
    {
        took.gpu_memory = Some(Size(before.0 - least.0));
    }
    Ok(outcome)
}

async fn keep_the_least(gauges: &Gauges, least: &mut Size) -> Infallible {
    loop {
        sleep(TIME_BETWEEN_LOOKS).await;
        if let Some(free) = gauges.free_gpu_memory().await {
            *least = free.min(*least);
        }
    }
}
