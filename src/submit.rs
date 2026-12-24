//! Carries a job through, from its manifest to its results folder.

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result, ensure};

use crate::job::{Manifest, UnitFile, Work, WorkUnit};
use crate::node::Node;
use crate::progress::Progress;
use crate::quantity::count;
use crate::reduce;
use crate::requester::Delivery;
use crate::scheduler::Scheduler;
use crate::store::Reservation;

/// Where the units of a round find the state left by the previous one.
const STATE_FOLDER: &str = "in/state/";

/// Runs the job described by a manifest and saves its results in a new folder.
/// Dropping the future cancels the job.
pub async fn run_job(
    node: Arc<Node>,
    manifest: &Path,
    results: &Path,
    progress: Progress,
) -> Result<()> {
    ensure!(
        !results.exists(),
        "{} already exists: delete it, or choose another folder with --results",
        results.display()
    );
    let started = Instant::now();
    let manifest = Manifest::read(manifest)?;
    let files = {
        let (manifest, node) = (manifest.clone(), node.clone());
        tokio::task::spawn_blocking(move || manifest.collect_files(&node.store)).await??
    };
    let _kept = node.store.reserve(&files)?;
    let (mut state, inputs): (Vec<UnitFile>, Vec<UnitFile>) =
        files.into_iter().partition(|file| file.path.starts_with(STATE_FOLDER));
    let mut _state_kept: Reservation;

    let job = format!("{}-{:08x}", manifest.job.name, rand::random::<u32>());
    let rounds = manifest.rounds();
    let mut scheduler = Scheduler::new(node.clone(), manifest.clone(), progress.clone());
    for round in 0..rounds {
        let files = [inputs.as_slice(), &state].concat();
        let units = units_of(&manifest, &job, round, &files.into());
        let deliveries = scheduler.run_round(units).await?;
        match &manifest.work {
            Work::Map { .. } => save_units(&node, &deliveries, results, None)?,
            Work::Rounds { state: name, .. } => {
                let folder = results.join(format!("round-{round}"));
                save_units(&node, &deliveries, &folder, Some(name))?;
                let average = average_states(&node, &deliveries, name)?;
                node.store.copy_out(&average, &results.join("state").join(name))?;
                state = vec![average];
                _state_kept = node.store.reserve(&state)?;
                progress.tell(format!("round {round} is done, {} to go", rounds - round - 1));
            }
        }
    }
    scheduler.tell_who_helped();
    progress.tell(format!(
        "done in {}: the results are in {}",
        count(started.elapsed().as_secs(), "second"),
        results.display()
    ));
    Ok(())
}

fn units_of(manifest: &Manifest, job: &str, round: u32, files: &Arc<[UnitFile]>) -> Vec<WorkUnit> {
    let units = manifest.units_per_round();
    let unit = |unit| WorkUnit {
        job: job.to_owned(),
        unit,
        units,
        round,
        seed: manifest.job.seed,
        image: manifest.job.image.clone(),
        run: manifest.job.run.clone(),
        limits: manifest.limits.clone(),
        files: files.clone(),
    };
    (0..units).map(unit).collect()
}

/// Saves the results of each unit in its own folder. The state is left out,
/// because it only matters once averaged.
fn save_units(
    node: &Node,
    deliveries: &[Delivery],
    folder: &Path,
    state: Option<&String>,
) -> Result<()> {
    for (unit, delivery) in deliveries.iter().enumerate() {
        let folder = folder.join(format!("unit-{unit}"));
        for file in &delivery.results {
            if Some(&file.path) != state {
                node.store.copy_out(file, &folder.join(file.safe_path()?))?;
            }
        }
    }
    Ok(())
}

/// Combines the states of a round into the one that the next round starts from.
fn average_states(node: &Node, deliveries: &[Delivery], name: &str) -> Result<UnitFile> {
    let mut states = Vec::new();
    for (unit, delivery) in deliveries.iter().enumerate() {
        let state = delivery.results.iter().find(|file| file.path == name);
        states.push(state.with_context(|| format!("unit {unit} did not write its state, {name}"))?);
    }
    let (hash, size) = match states.as_slice() {
        [only] => (only.hash, only.size),
        _ => {
            let contents = states.iter().map(|state| node.store.read(state.hash));
            let average = reduce::average(&contents.collect::<Result<Vec<_>>>()?)?;
            node.store.add(average.as_slice())?
        }
    };
    Ok(UnitFile { path: format!("{STATE_FOLDER}{name}"), hash, size })
}
