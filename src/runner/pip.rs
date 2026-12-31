//! Gets libraries from PyPI, for the jobs of this node's owner.
//!
//! This happens in a container like those of the units, except that it is the
//! only one that can reach the network. So it runs nothing but pip, and pip
//! takes only packages that are ready to use: to prepare the others, it would
//! run code that comes with them.

use std::fs;
use std::path::Path;
use std::pin::pin;

use anyhow::{Context, Result, bail};
use bollard::models::{ContainerCreateBody, HostConfig};
use tokio::sync::mpsc;

use super::Outcome;
use super::docker::{DockerRunner, locked_down};
use super::image::Image;
use crate::job::{Limits, Program, UnitFile};
use crate::libraries::FOLDER;
use crate::machine::Device;
use crate::screen::{Screen, Update};
use crate::text::printable;

/// Whatever comes after this is a library, and not an option.
const PIP: &str = "python -m pip install --user --only-binary :all: --progress-bar off \
                   --no-warn-script-location --constraint /job/versions.txt --";
const ENVIRONMENT: [&str; 6] = [
    // This is where "--user" puts the libraries.
    "PYTHONUSERBASE=/out",
    // The usual place, /tmp, may be too small for what it downloads.
    "TMPDIR=/out",
    // Any date will do. With one, Python recognises its compiled files by their
    // content. Without, it does so by dates, which change on other machines.
    "SOURCE_DATE_EPOCH=315532800",
    // Some images protect their own libraries, but these go somewhere else.
    "PIP_BREAK_SYSTEM_PACKAGES=1",
    "PIP_NO_CACHE_DIR=1",
    "PIP_DISABLE_PIP_VERSION_CHECK=1",
];
/// Large libraries have thousands of files, and a unit can bring about as many
/// as these.
const MOST_FILES: usize = 50_000;

impl DockerRunner {
    /// Returns the files of the libraries of a job, and of those that they need,
    /// with the paths where units look for them.
    pub(super) async fn files_of(
        &self,
        job: &Program,
        image: &Image,
        output: mpsc::Sender<String>,
    ) -> Result<Vec<UnitFile>> {
        let python = image.python.as_ref().context("there is no Python in its image")?;
        // If another job is getting some libraries, they may be the same.
        let mut shelf = self.shelf.lock().await;
        if let Some(files) = shelf.find(&image.id, job, &self.store) {
            return Ok(files);
        }
        let files = match self.run_pip(job, image, output).await? {
            Outcome::Finished { results, .. } => results,
            Outcome::Failed { reason, .. } => bail!(reason),
        };
        let place = |file: UnitFile| {
            let path = format!("{FOLDER}{python}/{}", file.path);
            UnitFile { path, ..file }
        };
        let files: Vec<UnitFile> = files.into_iter().map(place).collect();
        shelf.put(&image.id, job, files.clone())?;
        Ok(files)
    }

    async fn run_pip(
        &self,
        job: &Program,
        image: &Image,
        output: mpsc::Sender<String>,
    ) -> Result<Outcome> {
        let limits = Limits { cpus: 1, ..Default::default() };
        let inputs = self.empty_inputs()?;
        // The image has such a list too, and pip respects both.
        fs::write(inputs.path().join("job/versions.txt"), job.versions.join("\n"))?;
        let body = container_for_pip(&job.libraries, image, &limits, inputs.path());
        let screen = Screen::default();
        let mut reader = screen.read();
        let mut run = pin!(self.run_container(body, &limits, MOST_FILES, &screen));
        let outcome = loop {
            tokio::select! {
                outcome = &mut run => break outcome,
                update = reader.next() => show_downloads(update, &output).await,
            }
        };
        if let Some(update) = reader.rest() {
            show_downloads(update, &output).await;
        }
        outcome
    }
}

/// The other lines are about how pip chooses the versions.
async fn show_downloads(update: Update, output: &mpsc::Sender<String>) {
    let lines = update.lines.iter().map(|line| printable(line));
    for line in lines.filter(|line| line.starts_with("Downloading ")) {
        // If nobody listens any more, there is nothing to do about it.
        let _ = output.send(line).await;
    }
}

fn container_for_pip(
    libraries: &[String],
    image: &Image,
    limits: &Limits,
    inputs: &Path,
) -> ContainerCreateBody {
    let command = PIP.split(' ').map(str::to_owned).chain(libraries.iter().cloned());
    let like_a_unit = locked_down(limits, Device::Cpu, inputs);
    let with_network = HostConfig { network_mode: Some("bridge".into()), ..like_a_unit };
    ContainerCreateBody {
        image: Some(image.id.clone()),
        cmd: Some(command.collect()),
        env: Some(ENVIRONMENT.map(str::to_owned).to_vec()),
        host_config: Some(with_network),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pip_reaches_the_network_but_is_locked_down_like_a_unit_in_all_the_rest() {
        let (limits, inputs) = (Limits::default(), Path::new("/inputs"));
        let image = Image { id: "id".into(), kind: "kind".into(), speed: 1.0, python: None };
        let container = container_for_pip(&["timm".into()], &image, &limits, inputs);
        let pip = container.host_config.unwrap();
        let unit = locked_down(&limits, Device::Cpu, inputs);
        assert_eq!(pip.network_mode.as_deref(), Some("bridge"));
        assert_eq!(unit.network_mode.as_deref(), Some("none"));
        assert_eq!(HostConfig { network_mode: unit.network_mode.clone(), ..pip }, unit);

        let command = container.cmd.unwrap().join(" ");
        assert!(command.contains("--only-binary :all:"), "it would run code that comes with timm");
        assert!(command.ends_with(" -- timm"), "it could be an option");
    }
}
