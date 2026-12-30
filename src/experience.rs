//! How much a job asks of each machine, as far as we know.
//!
//! Whoever trains a network sends the same manifest again and again, with some changes
//! in between. So even before a new job has done anything, there is a good guess of how
//! long it takes, and of which machines are good at it.

use std::collections::BTreeMap;
use std::mem;
use std::path::Path;

use anyhow::Result;

use crate::dispatcher::Choice;
use crate::jobs::Jobs;
use crate::net::NodeId;
use crate::net::speed::Line;
use crate::offers::Offer;
use crate::price::Price;

#[derive(Debug, Default, PartialEq)]
pub struct Experience {
    /// How much work the last unit was that each machine has done. This says more than
    /// the units of others, because no machine is as fast as its speed in everything.
    work_on: BTreeMap<NodeId, f64>,
    /// How many bytes a unit gives back.
    size_of_results: u64,
    /// Whether the last attempt has already done something. The others have ended.
    has_begun: bool,
}

impl Experience {
    /// What we know from the other times that this manifest was sent and split into as
    /// many units. If it was split in another way, its units were something else.
    pub fn with(jobs: &Jobs, manifest: &Path, units: u32) -> Result<Experience> {
        let mut known = Experience::default();
        for job in jobs.list().iter().rev().filter(|job| job.path == manifest) {
            // Each round may have had another number of units. Those that do not depend
            // on each other are always as many as at the beginning, but some may be missing.
            if job.manifest.has_rounds() {
                known.add_earlier(jobs.diary.last_work(job.number, Some(units))?);
            } else if job.manifest.units_per_round() == units {
                known.add_earlier(jobs.diary.last_work(job.number, None)?);
            }
            if known.size_of_results == 0 {
                let state = jobs.diary.state_of(job.number)?;
                known.size_of_results = state.map_or(0, |state| state.size);
            }
        }
        Ok(known)
    }

    /// Takes note of a unit that a machine has done in a new attempt.
    pub fn learn(&mut self, machine: NodeId, work: f64, size_of_results: u64) {
        self.size_of_results = size_of_results;
        // The first unit shows how much the job has changed. If another one takes longer,
        // this is because of the machine.
        if !mem::replace(&mut self.has_begun, true) {
            let earlier = mem::take(&mut self.work_on);
            self.work_on.insert(machine, work);
            self.add_earlier(earlier);
        }
        self.work_on.insert(machine, work);
    }

    /// Adds what an earlier attempt tells about other machines. The job may have grown
    /// since then, and a machine that has worked on both shows by how much.
    fn add_earlier(&mut self, earlier: BTreeMap<NodeId, f64>) {
        let growth_on = |(machine, work): (&NodeId, &f64)| Some(work / earlier.get(machine)?);
        // Some machine may say that it has needed no time at all.
        let growth = self.work_on.iter().filter_map(growth_on).find(|growth| growth.is_normal());
        let growth = growth.unwrap_or(1.0);
        for (machine, work) in earlier {
            self.work_on.entry(machine).or_insert(work * growth);
        }
    }

    /// What to expect of a machine that offers this. A state of this size has to travel
    /// there in every round, and so many bytes of `files` only before the first.
    pub fn expect_of(
        &self,
        machine: NodeId,
        offer: Option<Offer>,
        line: Line,
        state: u64,
        files: u64,
    ) -> Choice {
        // The first round may find no state, but it leaves one to those that follow.
        let state = if state > 0 { state } else { self.size_of_results };
        Choice {
            offer,
            has_failed: false,
            work: self.work_on.get(&machine).copied(),
            seconds_to_begin: line.seconds_for(files, 0),
            seconds_per_round: line.seconds_for(state, self.size_of_results),
        }
    }

    /// How much work a unit is, whoever does it. Missing if we do not know.
    pub fn usual_work(&self, us: NodeId) -> Option<f64> {
        let mut price = Price::default();
        self.work_on.iter().for_each(|(machine, work)| price.learn(*work, *machine == us));
        Some(price.now()).filter(|work| *work > 0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::job::UnitFile;
    use crate::jobs::tests::{INDEPENDENT, TRAINING, add_to, no_jobs};
    use crate::round::tests::someone;

    /// Takes note that the round of a job is over, and that each unit was so much work
    /// for a machine.
    fn finish(jobs: &Jobs, job: u32, round: u32, units: &[(u8, f64)]) {
        let units: Vec<_> = units.iter().map(|(who, work)| (someone(*who), *work)).collect();
        let hash = "0".repeat(64).parse().unwrap();
        let state = UnitFile { path: "state".into(), hash, size: 1000 + u64::from(round) };
        jobs.diary.round_is_over(job, round, &units, &state).unwrap();
    }

    /// What the job was on each machine.
    fn known(jobs: &Jobs, units: u32) -> Vec<(u8, f64)> {
        in_order(&Experience::with(jobs, Path::new("/job.toml"), units).unwrap())
    }

    fn in_order(known: &Experience) -> Vec<(u8, f64)> {
        let work_on = |number| Some((number, *known.work_on.get(&someone(number))?));
        (0..9).filter_map(work_on).collect()
    }

    #[test]
    fn the_last_unit_of_each_machine_counts() {
        let jobs = no_jobs();
        assert_eq!(known(&jobs, 2), []);
        let [first, second, _third] = [(); 3].map(|()| add_to(&jobs, TRAINING).number);
        finish(&jobs, first, 2, &[(1, 5.0), (2, 8.0)]);
        finish(&jobs, second, 0, &[(1, 5.5), (3, 6.0)]);
        finish(&jobs, second, 1, &[(1, 5.0), (3, 6.5)]);
        // The third has done nothing yet.
        assert_eq!(known(&jobs, 2), [(1, 5.0), (2, 8.0), (3, 6.5)]);
        let of = |manifest| Experience::with(&jobs, Path::new(manifest), 2).unwrap();
        assert_eq!(of("/job.toml").size_of_results, 1001);
        assert_eq!(of("/other.toml"), Experience::default());
    }

    #[test]
    fn a_job_that_has_grown_on_one_machine_has_grown_on_all() {
        let jobs = no_jobs();
        let [first, second] = [(); 2].map(|()| add_to(&jobs, TRAINING).number);
        finish(&jobs, first, 0, &[(1, 5.0), (2, 8.0)]);
        finish(&jobs, second, 0, &[(1, 10.0), (1, 10.0)]);
        assert_eq!(known(&jobs, 2), [(1, 10.0), (2, 16.0)]);

        let after = |machine, work| {
            let mut now = Experience::with(&jobs, Path::new("/job.toml"), 2).unwrap();
            now.learn(someone(machine), work, 1);
            now
        };
        assert_eq!(in_order(&after(2, 4.0)), [(1, 2.5), (2, 4.0)]);
        // Neither of these says anything about the others.
        assert_eq!(in_order(&after(3, 90.0)), [(1, 10.0), (2, 16.0), (3, 90.0)]);
        assert_eq!(in_order(&after(1, 0.0)), [(1, 0.0), (2, 16.0)]);
        // Now the job is known, so this one has become slower by itself.
        let mut now = after(2, 4.0);
        now.learn(someone(2), 9.0, 3);
        assert_eq!((in_order(&now), now.size_of_results), (vec![(1, 2.5), (2, 9.0)], 3));
    }

    #[test]
    fn rounds_that_were_split_in_another_way_say_nothing() {
        let jobs = no_jobs();
        let [first, second] = [(); 2].map(|()| add_to(&jobs, TRAINING).number);
        finish(&jobs, first, 0, &[(1, 5.0), (2, 6.0)]);
        // This one has begun with two units, and its owner has made it whole.
        finish(&jobs, second, 0, &[(1, 5.0), (3, 6.5)]);
        finish(&jobs, second, 1, &[(1, 11.0)]);
        assert_eq!(known(&jobs, 1), [(1, 11.0)]);
        assert_eq!(known(&jobs, 2), [(1, 5.0), (2, 6.0), (3, 6.5)]);
        assert_eq!(known(&jobs, 3), []);
    }

    #[test]
    fn units_that_do_not_depend_on_each_other_count_even_if_some_are_missing() {
        let jobs = no_jobs();
        let job = add_to(&jobs, INDEPENDENT).number;
        jobs.diary.unit_is_done(job, 3, someone(1), 5.0).unwrap();
        assert_eq!(known(&jobs, 4), [(1, 5.0)]);
        assert_eq!(known(&jobs, 1), [], "there were four of them");
    }

    #[test]
    fn what_a_unit_was_for_us_says_more_than_what_others_claim() {
        let work_on = BTreeMap::from([(someone(0), 5.0), (someone(1), 80.0), (someone(2), 90.0)]);
        let known = Experience { work_on, ..Experience::default() };
        assert_eq!(known.usual_work(someone(0)), Some(5.0));
        assert_eq!(known.usual_work(someone(3)), Some(80.0));
        assert_eq!(Experience::default().usual_work(someone(0)), None);
    }
}
