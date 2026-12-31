//! A unit that runs on this machine, whoever is there to see it.
//!
//! It has a task of its own, which goes on while others speak about it. So a requester
//! that does not listen cannot keep it running past its limits. And one that is out of
//! reach for a while finds it further on, as long as somebody here still wants it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::watch;
use tokio::task::JoinSet;
use tracing::info;

use crate::gpu_memory;
use crate::job::WorkUnit;
use crate::machine::Device;
use crate::net::NodeId;
use crate::node::Node;
use crate::queue::Turn;
use crate::runner::{MachineInfo, Outcome};
use crate::screen::Screen;
use crate::store::Reservation;

/// A unit that is running, or has ended. If all who want it have dropped this, it stops.
pub struct Run {
    pub machine: MachineInfo,
    /// What the unit prints.
    pub screen: Screen,
    end: watch::Receiver<Option<End>>,
    /// Whether it still has its part of the machine.
    has_its_turn: Arc<AtomicBool>,
    _task: JoinSet<()>,
}

/// How a run has ended.
#[derive(Clone)]
pub enum End {
    /// The unit has done its work, or has gone wrong.
    Over(Outcome),
    /// Our owner has taken the machine back.
    TakenBack,
    /// This machine was not able to run it, for this reason.
    Broken(String),
}

impl Run {
    /// Runs a unit in its turn. Its files are here, and have a reservation.
    pub fn start(
        node: &Node,
        requester: NodeId,
        unit: &WorkUnit,
        (machine, turn): (MachineInfo, Turn),
        files: Reservation,
    ) -> Arc<Run> {
        info!("running {} for {}", unit.describe(), node.name_of(requester));
        turn.is_for(unit.describe());
        let (runner, queue, unit) = (node.runner.clone(), node.queue.clone(), unit.clone());
        let (screen, device, gauges) = (Screen::default(), machine.device, node.gauges.clone());
        let (tell, end) = watch::channel(None);
        let mut task = JoinSet::new();
        let copy = screen.clone();
        let has_its_turn = Arc::new(AtomicBool::new(true));
        let has_turn = has_its_turn.clone();
        task.spawn(async move {
            let work = async {
                let work = runner.run(&unit, device, &copy);
                match device {
                    Device::Cpu => work.await,
                    Device::Cuda => gpu_memory::watch(&gauges, work).await,
                }
            };
            let end = tokio::select! {
                // What has just ended is not thrown away.
                biased;
                outcome = work => match outcome {
                    Ok(outcome) => End::Over(outcome),
                    Err(error) => End::Broken(format!("{error:#}")),
                },
                () = queue.wait_until_taken_back_from(requester) => End::TakenBack,
            };
            has_turn.store(false, Ordering::SeqCst);
            // Whoever hears of the end finds this part of the machine free again.
            drop((turn, files));
            tell.send_replace(Some(end));
        });
        Arc::new(Run { machine, screen, end, has_its_turn, _task: task })
    }

    /// Whether it still has its part of the machine. It gives that back a moment before it
    /// says how it has ended.
    pub fn has_its_turn(&self) -> bool {
        self.has_its_turn.load(Ordering::SeqCst)
    }

    pub async fn wait_for_the_end(&self) -> End {
        let mut end = self.end.clone();
        let end = end.wait_for(Option::is_some).await.map(|end| end.clone());
        end.ok().flatten().unwrap_or_else(|| End::Broken("it has crashed".into()))
    }
}
