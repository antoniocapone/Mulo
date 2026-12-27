//! Helps our owner to choose a job: it looks for manifests in the folders of
//! this machine, and says what one of them asks for before it is sent.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use axum::Json;
use axum::extract::{Query, State};
use serde::{Deserialize, Serialize};

use super::{Refusal, refuse};
use crate::inputs::{self, Sources};
use crate::job::{Limits, Manifest, Work};
use crate::jobs;
use crate::node::Node;

#[derive(Deserialize)]
pub struct Place {
    path: Option<PathBuf>,
}

/// What may lead to a manifest.
#[derive(Serialize)]
pub struct Folder {
    path: PathBuf,
    parent: Option<PathBuf>,
    folders: Vec<String>,
    manifests: Vec<String>,
}

/// What there is to know about a job before sending it.
#[derive(Serialize)]
pub struct Plan {
    name: String,
    /// Where its manifest is, and usually its scripts too.
    folder: PathBuf,
    work: Work,
    limits: Limits,
    /// Those that it brings along.
    libraries: Vec<String>,
    /// The jobs that are still making what it needs.
    waits_for: BTreeSet<u32>,
    /// A new folder for the results, which our owner can change.
    results: PathBuf,
    /// Why this machine cannot take part, if so.
    problem_here: Option<String>,
}

/// Starts from the owner's home, if no place is given.
pub async fn show_folder(Query(place): Query<Place>) -> Result<Json<Folder>, Refusal> {
    let path = place.path.or_else(std::env::home_dir).unwrap_or("/".into());
    look_into(&path).map(Json).map_err(refuse)
}

pub async fn show_manifest(
    State(node): State<Arc<Node>>,
    Query(place): Query<Place>,
) -> Result<Json<Plan>, Refusal> {
    plan(&node, &place.path.unwrap_or_default()).map(Json).map_err(refuse)
}

fn look_into(path: &Path) -> Result<Folder> {
    let entries = fs::read_dir(path)
        .with_context(|| format!("cannot look into the folder {}", path.display()))?;
    let (mut folders, mut manifests) = (Vec::new(), Vec::new());
    for entry in entries {
        let entry = entry?;
        let (path, name) = (entry.path(), entry.file_name().to_string_lossy().into_owned());
        if name.starts_with('.') {
            continue;
        } else if path.is_dir() {
            folders.push(name);
        } else if Manifest::seems_to_be(&path) {
            manifests.push(name);
        }
    }
    folders.sort_by_key(|name| name.to_lowercase());
    manifests.sort_by_key(|name| name.to_lowercase());
    let parent = path.parent().map(Path::to_owned);
    Ok(Folder { path: path.to_owned(), parent, folders, manifests })
}

fn plan(node: &Node, path: &Path) -> Result<Plan> {
    ensure!(path.is_absolute(), "write the whole path of the manifest, from /");
    let Sources { manifest, waits_for, .. } =
        inputs::find(&node.jobs.list(), Manifest::read(path)?, None)?;
    let device = node.queue.device_for(node.id, &manifest.needs(&[])?);
    Ok(Plan {
        folder: path.parent().unwrap_or(path).to_owned(),
        results: jobs::new_results(path, &manifest.job.name),
        name: manifest.job.name,
        work: manifest.work,
        limits: manifest.limits,
        libraries: manifest.job.libraries,
        waits_for,
        problem_here: device.err().map(|reason| format!("{reason:#}")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_shows_only_what_may_lead_to_a_job() {
        let project = Path::new(env!("CARGO_MANIFEST_DIR"));
        let folder = look_into(project).unwrap();
        assert!(folder.folders.contains(&"examples".into()));
        assert!(!folder.folders.contains(&".git".into()));
        assert!(folder.manifests.is_empty(), "Cargo.toml describes something else");
        let example = look_into(&project.join("examples/unet")).unwrap();
        assert_eq!(example.manifests, ["draw.toml", "infer.toml", "sweep.toml", "train.toml"]);
    }
}
