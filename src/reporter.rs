//! Tells our owner how a unit goes on some machine, and shows what it prints.

use std::sync::Arc;

use crate::job::Work;
use crate::jobs::Job;
use crate::machine::Device;
use crate::net::NodeId;
use crate::node::Node;
use crate::requester::News;
use crate::terminal::Place;
use crate::text::printable;

pub struct Reporter {
    job: Arc<Job>,
    round: u32,
    unit: u32,
    worker: NodeId,
    /// Which unit it is, and where, for the lines of the job.
    label: String,
    /// The same, for its screen.
    title: String,
    /// What to say once the unit has started.
    beginning: String,
    /// It gets a screen when it starts, and leaves it when this is dropped.
    place: Option<Place>,
    /// How many of its lines our owner has seen.
    seen: usize,
    /// How many of those that come now they have seen before.
    to_skip: usize,
}

impl Reporter {
    /// `what` is the news once the unit has started.
    pub fn new(
        node: &Node,
        job: Arc<Job>,
        (round, unit): (u32, u32),
        (worker, device): (NodeId, Device),
        what: &str,
    ) -> Reporter {
        let (name, device) = (node.name_of(worker), device.name());
        let label = format!("{} on {name}", job.manifest.describe_unit(round, unit));
        // All units of a whole training have the same number, so it would say nothing.
        let title = match job.manifest.work {
            Work::Rounds { .. } if job.manifest.is_whole() => {
                format!("round {round} on {name} ({device})")
            }
            _ => format!("{label} ({device})"),
        };
        let beginning = format!("{label}: {what} ({device})");
        let (place, seen, to_skip) = (None, 0, 0);
        Reporter { job, round, unit, worker, label, title, beginning, place, seen, to_skip }
    }

    pub fn hear(&mut self, news: News) {
        match news {
            News::Started if self.place.is_none() => {
                self.job.progress.tell(self.beginning.clone());
                self.place = Some(self.job.terminal.open(self.unit, self.worker, &self.title));
            }
            // We had lost sight of it, and here it is again.
            News::Started => self.to_skip = self.seen,
            News::Files(how_it_goes) => self.tell(&how_it_goes),
            News::Printed(update) => {
                let lines = update.lost + update.lines.len();
                let known = lines.min(self.to_skip);
                self.to_skip -= known;
                self.seen += lines - known;
                let update = update.without_first(known);
                let lines = update.lines_with_gap().map(|line| printable(&line));
                lines.filter(|line| !line.is_empty()).for_each(|line| self.tell(&line));
                self.place.iter().for_each(|place| place.show(&update));
            }
        }
    }

    /// Whether this is about the round that a machine is doing of a whole training.
    pub fn is_about(&self, unit: (u32, u32), worker: NodeId) -> bool {
        (self.round, self.unit, self.worker) == (unit.0, unit.1, worker)
    }

    fn tell(&self, line: &str) {
        self.job.progress.tell(format!("{}: {line}", self.label));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::tests::{TRAINING, add_to, no_jobs};
    use crate::round::tests::someone;
    use crate::screen::Update;

    #[test]
    fn our_owner_sees_each_line_once_even_if_we_lose_sight_of_the_unit() {
        let job = add_to(&no_jobs(), TRAINING);
        let mut reporter = Reporter {
            job: job.clone(),
            round: 3,
            unit: 0,
            worker: someone(1),
            label: "round 3 on pc".into(),
            title: "round 3 on pc (cpu)".into(),
            beginning: "round 3 on pc: started".into(),
            place: None,
            seen: 0,
            to_skip: 0,
        };
        let printed = |lost, lines: &[&str]| {
            let lines = lines.iter().map(ToString::to_string).collect();
            News::Printed(Update { lost, lines, unfinished: Vec::new() })
        };
        reporter.hear(News::Started);
        reporter.hear(printed(0, &["one"]));
        reporter.hear(printed(0, &["two", "three"]));
        // When we find it again, its machine shows all that is still on the screen.
        reporter.hear(News::Started);
        reporter.hear(printed(1, &["two"]));
        reporter.hear(printed(0, &["three", "four"]));
        reporter.hear(News::Started);
        reporter.hear(printed(5, &["six"]));
        reporter.hear(printed(0, &["seven"]));

        let lines: Vec<String> = job.progress.report().lines.iter().cloned().collect();
        let gap = "── 1 line missing here ──";
        let after_the_beginning = ["one", "two", "three", "four", gap, "six", "seven"];
        let expected = after_the_beginning.map(|line| format!("round 3 on pc: {line}"));
        assert_eq!(lines[0], "round 3 on pc: started");
        assert_eq!(lines[1..], expected);
        assert_eq!(job.terminal.tabs().len(), 1);
    }
}
