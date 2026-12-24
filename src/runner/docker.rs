//! Runs work units in locked-down Docker containers.
//!
//! A unit is someone else's program. Its container has no network, no
//! privileges and fixed limits. Never relax these to make a job work.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use bollard::errors::Error as DockerError;
use bollard::models::{
    ContainerCreateBody, DeviceRequest, HostConfig, HostConfigLogConfig, Mount, MountType,
};
use bollard::query_parameters::{
    CreateContainerOptionsBuilder, DataUsageOptions, DownloadFromContainerOptionsBuilder,
    InspectContainerOptions, InspectImageOptions, ListContainersOptionsBuilder, LogsOptionsBuilder,
    RemoveContainerOptionsBuilder, StartContainerOptions, WaitContainerOptions,
    WaitContainerOptionsBuilder,
};
use bollard::{BollardRequest, Docker};
use futures_util::{StreamExt, TryStreamExt};
use tokio::sync::{RwLock, mpsc};
use tokio_util::io::{StreamReader, SyncIoBridge};
use tracing::{info, warn};

use crate::job::{Limits, UnitFile, WorkUnit};
use crate::machine::{Device, Machine};
use crate::quantity::Size;
use crate::results;
use crate::runner::{MachineInfo, Outcome, Runner, printable};
use crate::settings::Settings;
use crate::store::Store;

/// Marks our containers, to find those that a crash has left behind.
const OWNER_LABEL: &str = "mulo.node";
/// Images with the same text in this label give the same results.
const CONTENTS_LABEL: &str = "mulo.contents";
/// The user "nobody", who owns nothing on this machine.
const NOBODY: &str = "65534:65534";
const MOST_PROCESSES: i64 = 512;
const SIZE_CHECK_INTERVAL: Duration = Duration::from_secs(2);
/// How much of a unit's output is quoted when it fails.
const LAST_LINES: usize = 20;
/// What a program returns when the system killed it.
const KILLED: i64 = 137;
/// How Docker answers when it is told twice to remove a container.
const ALREADY_BEING_REMOVED: u16 = 409;
const ALREADY_GONE: u16 = 404;

pub struct DockerRunner {
    docker: Docker,
    pub(super) store: Arc<Store>,
    /// Where the inputs of running units are laid out.
    pub(super) folder: PathBuf,
    images: HashMap<(String, Device), Image>,
    /// Once this is true, no container starts.
    closing: Arc<RwLock<bool>>,
}

/// An approved image. It is remembered by its exact content, so giving its
/// name to another image later changes nothing.
pub(super) struct Image {
    pub(super) id: String,
    /// The processor and the libraries: what decides how results are rounded.
    pub(super) kind: String,
    speed: f64,
}

/// A container that disappears, with everything it wrote, when dropped.
struct Container {
    docker: Docker,
    name: String,
}

impl DockerRunner {
    pub async fn start(
        node_folder: &Path,
        store: Arc<Store>,
        settings: &Settings,
        machine: &Machine,
    ) -> Result<DockerRunner> {
        let docker = Docker::connect_with_defaults()
            .context("cannot find Docker: is it installed?")?
            .with_request_modifier(ask_only_about_volumes);
        docker
            .ping()
            .await
            .context("cannot reach Docker: is it running, and may this user use it?")?;

        let folder = node_folder.join("units");
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder)?;

        let (images, closing) = (HashMap::new(), Arc::default());
        let mut runner = DockerRunner { docker, store, folder, images, closing };
        // Some may be left from a crash.
        runner.remove_containers().await?;
        for (name, image) in &settings.images {
            // The image made for GPUs works without one too.
            runner.approve(name, Device::Cpu, &[&image.cpu, &image.cuda], machine).await;
            // Even if the GPU is not lent now, its owner may lend it later.
            if machine.gpu.is_ok() {
                runner.approve(name, Device::Cuda, &[&image.cuda], machine).await;
            }
        }
        ensure!(
            !runner.images.is_empty(),
            "none of the images in settings.toml is on this machine: \
             the README explains how to build \"torch\""
        );
        Ok(runner)
    }

    /// Lets jobs use an image under this name: the first of `tags` that works.
    async fn approve(&mut self, name: &str, device: Device, tags: &[&str], machine: &Machine) {
        for tag in tags {
            match self.find_image(tag, device, machine).await {
                Ok(image) => {
                    info!("image \"{name}\" is ready on the {}: {}", device.name(), image.kind);
                    self.images.insert((name.to_owned(), device), image);
                    return;
                }
                Err(error) => info!("cannot use {tag} on the {}: {error:#}", device.name()),
            }
        }
    }

    async fn find_image(&self, tag: &str, device: Device, machine: &Machine) -> Result<Image> {
        let details = self.docker.inspect_image(tag, None::<InspectImageOptions>).await?;
        let id = details.id.context("Docker did not give the image's ID")?;
        let labels = details.config.and_then(|config| config.labels).unwrap_or_default();
        let contents = labels.get(CONTENTS_LABEL).unwrap_or(&id);
        let chip = match (device, &machine.gpu) {
            (Device::Cpu, _) => &machine.processor,
            (Device::Cuda, Ok(name)) => name,
            (Device::Cuda, Err(reason)) => anyhow::bail!("{reason:#}"),
        };
        let kind = format!("{chip}, {contents}");
        let mut image = Image { id, kind, speed: 1.0 };
        image.speed = match (self.measure_speed(&image, device).await, device) {
            (Ok(speed), _) => speed,
            // A GPU that fails here would fail in every job.
            (Err(error), Device::Cuda) => return Err(error),
            (Err(error), Device::Cpu) => {
                warn!("\"{tag}\" will earn little credit, because {error:#}");
                1.0
            }
        };
        Ok(image)
    }

    pub(super) async fn run_image(
        &self,
        image: &Image,
        unit: &WorkUnit,
        device: Device,
        output: mpsc::Sender<String>,
    ) -> Result<Outcome> {
        let inputs = tempfile::tempdir_in(&self.folder)?;
        for folder in ["job", "in"] {
            fs::create_dir(inputs.path().join(folder))?;
        }
        self.store.lay_out(&unit.files, inputs.path())?;
        let container = self.start_container(image, unit, device, inputs.path()).await?;

        let limits = &unit.limits;
        let started = Instant::now();
        let problem = tokio::select! {
            problem = container.run_to_the_end(output) => problem?,
            () = tokio::time::sleep(limits.timeout.as_duration()) => {
                Some(format!("it was stopped after {}, the most it asked for", limits.timeout))
            }
            result = container.wait_until_it_writes(limits.results) => {
                result?;
                Some(format!("it was stopped because it wrote more than {}", limits.results))
            }
        };
        if let Some(reason) = problem {
            return Ok(Outcome::Failed { reason });
        }

        let seconds = started.elapsed().as_secs_f64();
        Ok(match container.collect_results(&self.store, limits.results).await {
            Ok(results) => Outcome::Finished { results, seconds },
            Err(error) => Outcome::Failed { reason: format!("{error:#}") },
        })
    }

    /// Docker creates a container that it was asked for even if we stop
    /// listening. So this always goes on to the end, in a task of its own. If
    /// nobody wants the container by then, it is dropped and thus removed.
    async fn start_container(
        &self,
        image: &Image,
        unit: &WorkUnit,
        device: Device,
        inputs: &Path,
    ) -> Result<Container> {
        let closing = self.closing.clone().read_owned().await;
        ensure!(!*closing, "the node is closing");
        let environment = [
            format!("MULO_UNIT={}", unit.unit),
            format!("MULO_UNITS={}", unit.units),
            format!("MULO_ROUND={}", unit.round),
            format!("MULO_SEED={}", unit.seed),
            format!("MULO_DEVICE={}", device.name()),
            // Libraries count the machine's processors, not those they may use.
            format!("OMP_NUM_THREADS={}", unit.limits.cpus),
            format!("MKL_NUM_THREADS={}", unit.limits.cpus),
        ];
        let owner = (OWNER_LABEL.to_owned(), self.folder.display().to_string());
        let body = ContainerCreateBody {
            image: Some(image.id.clone()),
            cmd: Some(unit.run.clone()),
            env: Some(environment.to_vec()),
            user: Some(NOBODY.into()),
            labels: Some(HashMap::from([owner])),
            host_config: Some(locked_down(&unit.limits, device, inputs)),
            ..Default::default()
        };
        let name = format!("mulo-{:016x}", rand::random::<u64>());
        let docker = self.docker.clone();
        let start = async move {
            let options = CreateContainerOptionsBuilder::default().name(&name).build();
            docker
                .create_container(Some(options), body)
                .await
                .context("cannot create a container")?;
            let container = Container { docker: docker.clone(), name };
            docker.start_container(&container.name, None::<StartContainerOptions>).await?;
            // Until here, a node that is closing waits for us.
            drop(closing);
            Ok(container)
        };
        tokio::spawn(start).await?
    }

    /// Removes all containers of this node, whatever they are doing.
    async fn remove_containers(&self) -> Result<()> {
        let ours = format!("{OWNER_LABEL}={}", self.folder.display());
        let options = ListContainersOptionsBuilder::default()
            .all(true)
            .filters(&HashMap::from([("label", vec![ours.as_str()])]))
            .build();
        for container in self.docker.list_containers(Some(options)).await? {
            let id = container.id.context("Docker listed a container without ID")?;
            remove_container(&self.docker, &id).await;
        }
        Ok(())
    }
}

#[async_trait]
impl Runner for DockerRunner {
    async fn run(
        &self,
        unit: &WorkUnit,
        device: Device,
        output: mpsc::Sender<String>,
    ) -> Result<Outcome> {
        let image = self.images.get(&(unit.image.clone(), device)).context("no such image")?;
        self.run_image(image, unit, device, output).await
    }

    fn describe(&self, image: &str, device: Device, cpus: u32) -> Result<MachineInfo> {
        let found = self.images.get(&(image.to_owned(), device)).with_context(|| {
            format!("it has no approved image \"{image}\" for the {}", device.name())
        })?;
        let parts = if device == Device::Cpu { f64::from(cpus) } else { 1.0 };
        Ok(MachineInfo { device, kind: found.kind.clone(), speed: found.speed * parts })
    }

    async fn stop_everything(&self) -> Result<()> {
        // This waits for the containers that are just being started.
        *self.closing.write().await = true;
        self.remove_containers().await
    }
}

/// Everything that a unit is not allowed to do.
fn locked_down(limits: &Limits, device: Device, inputs: &Path) -> HostConfig {
    // Docker takes zero for no limit at all.
    let cpus = limits.cpus.max(1);
    let memory = Some(limits.memory.0.max(1) as i64);
    let read_only = |name: &str| Mount {
        typ: Some(MountType::BIND),
        source: Some(inputs.join(name).display().to_string()),
        target: Some(format!("/{name}")),
        read_only: Some(true),
        ..Default::default()
    };
    let results =
        Mount { typ: Some(MountType::VOLUME), target: Some("/out".into()), ..Default::default() };
    let gpu = DeviceRequest {
        driver: Some("nvidia".into()),
        count: Some(-1),
        capabilities: Some(vec![vec!["gpu".into()]]),
        ..Default::default()
    };
    HostConfig {
        network_mode: Some("none".into()),
        readonly_rootfs: Some(true),
        cap_drop: Some(vec!["ALL".into()]),
        security_opt: Some(vec!["no-new-privileges".into()]),
        pids_limit: Some(MOST_PROCESSES),
        nano_cpus: Some(i64::from(cpus) * 1_000_000_000),
        memory,
        // The same as the memory: a unit cannot use swap on top of it.
        memory_swap: memory,
        shm_size: Some(1 << 30),
        tmpfs: Some(HashMap::from([("/tmp".into(), "rw,noexec,nosuid,nodev,size=1g".into())])),
        mounts: Some(vec![read_only("job"), read_only("in"), results]),
        // Without a limit, a unit could fill the disk just by printing.
        log_config: Some(HostConfigLogConfig {
            typ: Some("json-file".into()),
            config: Some(HashMap::from([
                ("max-size".into(), "1m".into()),
                ("max-file".into(), "1".into()),
            ])),
        }),
        device_requests: (device == Device::Cuda).then(|| vec![gpu]),
        ..Default::default()
    }
}

impl Container {
    /// Waits until the unit ends by itself. Returns what went wrong, if
    /// anything did.
    async fn run_to_the_end(&self, output: mpsc::Sender<String>) -> Result<Option<String>> {
        let last_lines = self.follow_output(output).await?;

        // This ends with an error when the program does, so we look at the
        // container instead.
        let _ = self.docker.wait_container(&self.name, None::<WaitContainerOptions>).next().await;
        let container =
            self.docker.inspect_container(&self.name, None::<InspectContainerOptions>).await?;
        let state = container.state.context("Docker did not say how the unit ended")?;
        let code = state.exit_code.context("Docker did not say how the unit ended")?;

        let quote = last_lines.join("\n");
        Ok(match code {
            0 => None,
            KILLED => {
                Some("it was killed, most likely for using more memory than it asked for".into())
            }
            _ if quote.is_empty() => Some(format!("its program ended with error {code}")),
            _ => Some(format!("its program ended with error {code}, after printing:\n{quote}")),
        })
    }

    /// Passes on what the unit prints, and returns the last lines.
    async fn follow_output(&self, output: mpsc::Sender<String>) -> Result<Vec<String>> {
        let options = LogsOptionsBuilder::default().follow(true).stdout(true).stderr(true).build();
        let mut lines = self.docker.logs(&self.name, Some(options));
        let mut last_lines = VecDeque::new();
        while let Some(line) = lines.next().await {
            let line = printable(&line?.to_string());
            if line.is_empty() {
                continue;
            }
            // When a unit prints faster than we can send, some lines are lost.
            // That is better than letting it slow down the node.
            let _ = output.try_send(line.clone());
            last_lines.push_back(line);
            if last_lines.len() > LAST_LINES {
                last_lines.pop_front();
            }
        }
        Ok(last_lines.into())
    }

    /// Returns once the unit has written more than `limit` to `/out`.
    async fn wait_until_it_writes(&self, limit: Size) -> Result<()> {
        let container =
            self.docker.inspect_container(&self.name, None::<InspectContainerOptions>).await?;
        let mut mounts = container.mounts.unwrap_or_default().into_iter();
        let results = mounts.find(|mount| mount.destination.as_deref() == Some("/out"));
        let volume = results.and_then(|mount| mount.name).context("/out is missing")?;
        while self.size_of(&volume).await? <= limit.0 {
            tokio::time::sleep(SIZE_CHECK_INTERVAL).await;
        }
        Ok(())
    }

    async fn size_of(&self, volume: &str) -> Result<u64> {
        let options = DataUsageOptions { verbose: true, ..Default::default() };
        let usage = self.docker.df(Some(options)).await?.volume_usage;
        // Units that write without a limit must not run, so not knowing is an
        // error. Docker answers this question since version 29.
        let volumes = usage
            .and_then(|usage| usage.items)
            .context("Docker cannot tell how much a unit has written: update it to version 29")?;
        let volume = volumes.iter().find(|item| item["Name"] == volume);
        volume.and_then(|item| item["UsageData"]["Size"].as_u64()).context("/out has disappeared")
    }

    async fn collect_results(&self, store: &Arc<Store>, limit: Size) -> Result<Vec<UnitFile>> {
        let options = DownloadFromContainerOptionsBuilder::default().path("/out").build();
        let archive = self.docker.download_from_container(&self.name, Some(options));
        let archive = StreamReader::new(archive.map_err(io::Error::other).boxed());
        let archive = SyncIoBridge::new(archive);
        let store = store.clone();
        tokio::task::spawn_blocking(move || results::unpack(archive, &store, limit)).await?
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        let (docker, name) = (self.docker.clone(), std::mem::take(&mut self.name));
        tokio::spawn(async move { remove_container(&docker, &name).await });
    }
}

/// Stops a container and deletes everything it wrote. Returns once it is gone.
async fn remove_container(docker: &Docker, name: &str) {
    let options = RemoveContainerOptionsBuilder::default().force(true).v(true).build();
    match docker.remove_container(name, Some(options)).await {
        Ok(()) => {}
        Err(DockerError::DockerResponseServerError { status_code: ALREADY_GONE, .. }) => {}
        Err(DockerError::DockerResponseServerError {
            status_code: ALREADY_BEING_REMOVED, ..
        }) => {
            let gone = WaitContainerOptionsBuilder::default().condition("removed").build();
            let _ = docker.wait_container(name, Some(gone)).next().await;
        }
        Err(error) => warn!("could not remove the container {name}: {error}"),
    }
}

/// Docker would measure all images too, which takes seconds. The library
/// cannot ask for volumes only, so we complete its request.
fn ask_only_about_volumes(mut request: BollardRequest) -> BollardRequest {
    if request.uri().path().ends_with("/system/df") {
        let complete = format!("{}&type=volume", request.uri());
        if let Ok(uri) = complete.parse() {
            *request.uri_mut() = uri;
        }
    }
    request
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_unit_starts_with_every_restriction_in_place() {
        let limits = Limits { cpus: 3, memory: Size::gigabytes(2), ..Default::default() };
        let config = locked_down(&limits, Device::Cpu, Path::new("/inputs"));

        assert_eq!(config.network_mode.as_deref(), Some("none"));
        assert_eq!(config.readonly_rootfs, Some(true));
        assert_eq!(config.cap_drop, Some(vec!["ALL".to_owned()]));
        assert_eq!(config.security_opt, Some(vec!["no-new-privileges".to_owned()]));
        assert_eq!(config.pids_limit, Some(512));
        assert_eq!(config.nano_cpus, Some(3_000_000_000));
        assert_eq!((config.memory, config.memory_swap), (Some(2 << 30), Some(2 << 30)));
        assert_ne!(config.privileged, Some(true));
        assert!(config.device_requests.is_none() && config.binds.is_none());

        let writable: Vec<_> = config
            .mounts
            .unwrap()
            .into_iter()
            .filter(|mount| mount.read_only != Some(true))
            .map(|mount| mount.target.unwrap())
            .collect();
        assert_eq!(writable, ["/out"]);
    }

    #[test]
    fn a_limit_of_zero_does_not_mean_unlimited() {
        let limits = Limits { cpus: 0, memory: Size(0), ..Default::default() };
        let config = locked_down(&limits, Device::Cpu, Path::new("/inputs"));
        assert!(config.nano_cpus > Some(0));
        assert!(config.memory > Some(0) && config.memory_swap == config.memory);
    }
}
