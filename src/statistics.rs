//! What a machine says about itself to those that its owner trusts.
//!
//! What it has and how much of it is lent is no secret. How busy it is now says
//! more about its owner, who can hide each detail. Whatever is hidden is never
//! sent, so nobody has to be trusted not to look.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use tokio::time::timeout;

use crate::load::{Load, Units};
use crate::net::protocol::{Conversation, Message, instead_of_an_answer};
use crate::net::{NodeId, fingerprint};
use crate::node::Node;
use crate::quantity::{Size, count};
use crate::text::printable;

/// A little more than the other machine takes to measure itself.
const PATIENCE: Duration = Duration::from_secs(5);
/// More than the name of any processor needs.
const LONGEST_NAME: usize = 80;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Description {
    /// Such as `AMD Ryzen 5 5600X`.
    pub processor: String,
    /// Such as `NVIDIA GeForce RTX 3060, 12 GB`. Missing if there is none to lend.
    pub gpu: Option<String>,
    pub cpus: u32,
    pub memory: Size,
    /// How much of all this others may use.
    pub lent_cpus: u32,
    pub lent_memory: Size,
    pub lends_gpu: bool,
    /// How busy it is, without what its owner hides.
    pub now: Load,
}

/// Describes this machine to another node.
pub async fn describe_ours(node: &Node, mut conversation: Conversation) -> Result<()> {
    let (machine, mut load) = (&node.machine, node.gauges.read().await);
    load.units = Some(node.queue.units());
    // Our owner may have changed something while we were measuring.
    let lent = node.queue.lent();
    let description = Description {
        processor: machine.processor.clone(),
        gpu: machine.gpu.as_ref().ok().map(ToString::to_string),
        cpus: machine.cpus,
        memory: machine.memory,
        lent_cpus: lent.cpus,
        lent_memory: lent.memory,
        lends_gpu: lent.gpu,
        now: load.without(&lent.hidden),
    };
    conversation.say(&Message::Description(Box::new(description))).await
}

/// Asks all machines that can be reached, and this one, to describe themselves.
/// Returns what they say under the fingerprint of each.
pub async fn ask_everyone(node: &Arc<Node>) -> BTreeMap<String, Vec<String>> {
    let ask = async |machine| (fingerprint(machine), ask(node, machine).await);
    join_all(node.workers().into_iter().map(ask)).await.into_iter().collect()
}

/// What a machine says about itself, or why it says nothing. This one answers as
/// it would to anybody else, so our owner sees exactly what others do.
pub async fn ask(node: &Arc<Node>, machine: NodeId) -> Vec<String> {
    let description = try_to_ask(node, machine).await;
    description.map_or_else(|error| vec![format!("{error:#}")], |known| known.in_words())
}

async fn try_to_ask(node: &Arc<Node>, machine: NodeId) -> Result<Description> {
    let ask = async {
        ensure!(
            machine == node.id || node.network.knows_our_questions(machine).await,
            "it has an older version of Mulo, which says no more: update it"
        );
        let mut conversation = node.talk_to(machine).await?;
        conversation.say(&Message::DescribeMachine).await?;
        match conversation.hear().await? {
            Message::Description(description) => Ok(*description),
            other => Err(instead_of_an_answer(other)),
        }
    };
    timeout(PATIENCE, ask).await.context("it does not say how it is")?
}

impl Description {
    /// Says what the machine is and, if there is something to say, how busy it is.
    fn in_words(&self) -> Vec<String> {
        let now = describe_load(&self.now);
        let now = (!now.is_empty()).then(|| format!("now: {now}"));
        [Some(self.describe_machine()), now].into_iter().flatten().collect()
    }

    fn describe_machine(&self) -> String {
        let shorten = |name: &str| printable(name).chars().take(LONGEST_NAME).collect::<String>();
        let lent = format!(
            "lends {} of {}, {} of {}{}",
            self.lent_cpus,
            count(self.cpus, "CPU"),
            self.lent_memory.in_words(),
            self.memory.in_words(),
            if self.gpu.is_some() && !self.lends_gpu { ", but not its GPU" } else { "" }
        );
        let gpu = self.gpu.as_deref().map(shorten);
        let parts = [gpu, Some(shorten(&self.processor)), Some(lent)];
        parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
    }
}

/// Such as `GPU 97%, 4 GB free, 71 °C · processor 12% · 20 GB of memory free`.
fn describe_load(load: &Load) -> String {
    let gpu = [
        load.gpu.map(|percentage| format!("{percentage}%")),
        load.free_gpu_memory.map(|size| format!("{} free", size.in_words())),
        load.temperature.map(|degrees| format!("{degrees} °C")),
    ];
    let gpu = gpu.into_iter().flatten().collect::<Vec<_>>().join(", ");
    let describe_units = |Units { running, waiting }| match waiting {
        0 => format!("{} running", count(running, "unit")),
        _ => format!("{} running, {waiting} waiting", count(running, "unit")),
    };
    let parts = [
        (!gpu.is_empty()).then(|| format!("GPU {gpu}")),
        load.processor.map(|percentage| format!("processor {percentage}%")),
        load.free_memory.map(|size| format!("{} of memory free", size.in_words())),
        load.units.map(describe_units),
    ];
    parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::load::Detail;

    fn busy() -> Load {
        Load {
            processor: Some(12),
            free_memory: Some(Size::gigabytes(20)),
            gpu: Some(97),
            free_gpu_memory: Some(Size::gigabytes(4)),
            temperature: Some(71),
            units: Some(Units { running: 1, waiting: 2 }),
        }
    }

    fn pc() -> Description {
        Description {
            processor: "AMD Ryzen 5 5600X".into(),
            gpu: Some("NVIDIA GeForce RTX 3060, 12 GB".into()),
            cpus: 12,
            memory: Size::gigabytes(32),
            lent_cpus: 8,
            lent_memory: Size::gigabytes(16),
            lends_gpu: true,
            now: busy(),
        }
    }

    #[test]
    fn a_machine_is_described_in_two_lines() {
        let expected = [
            "NVIDIA GeForce RTX 3060, 12 GB · AMD Ryzen 5 5600X · lends 8 of 12 CPUs, 16 GB of 32 GB",
            "now: GPU 97%, 4 GB free, 71 °C · processor 12% · 20 GB of memory free · 1 unit running, \
             2 waiting",
        ];
        assert_eq!(pc().in_words(), expected);
        let without_gpu = Description { lends_gpu: false, ..pc() };
        assert!(without_gpu.in_words()[0].ends_with("16 GB of 32 GB, but not its GPU"));
        let small = Description { gpu: None, lends_gpu: false, cpus: 1, lent_cpus: 1, ..pc() };
        assert_eq!(small.in_words()[0], "AMD Ryzen 5 5600X · lends 1 of 1 CPU, 16 GB of 32 GB");
    }

    #[test]
    fn whatever_an_owner_hides_is_missing_and_the_rest_is_still_there() {
        let remaining = [
            (Detail::Processor, "GPU 97%, 4 GB free, 71 °C · 20 GB of memory free · 1 unit"),
            (Detail::Memory, "GPU 97%, 4 GB free, 71 °C · processor 12% · 1 unit"),
            (Detail::Gpu, "GPU 71 °C · processor 12% · 20 GB of memory free · 1 unit"),
            (Detail::Temperature, "GPU 97%, 4 GB free · processor 12% · 20 GB of memory free · 1"),
            (Detail::Units, "GPU 97%, 4 GB free, 71 °C · processor 12% · 20 GB of memory free"),
        ];
        for (detail, expected) in remaining {
            let shown = describe_load(&busy().without(&[detail].into()));
            assert!(shown.starts_with(expected), "without {detail:?}: {shown}");
            assert_eq!(shown.contains("running"), detail != Detail::Units);
        }
        let everything = remaining.map(|(detail, _)| detail).into();
        assert_eq!(busy().without(&everything), Load::default());
        let hidden = Description { now: Load::default(), ..pc() };
        assert_eq!(hidden.in_words(), pc().in_words()[..1]);
    }

    #[test]
    fn a_strange_description_does_no_harm() {
        let strange = Description {
            processor: format!("\x1b[2J{}", "x".repeat(10_000)),
            gpu: Some("\u{202e}\n".into()),
            memory: Size(u64::MAX),
            now: Load { processor: Some(u32::MAX), ..busy() },
            ..pc()
        };
        for line in strange.in_words() {
            assert!(line.chars().count() < 300 && !line.contains(char::is_control), "{line}");
        }
    }
}
