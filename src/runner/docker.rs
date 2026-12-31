//! Runs work units in locked-down Docker containers.
//!
//! A unit is someone else's program. Its container has no network, no
//! privileges and fixed limits. Never relax these to make a job work.

use std::collections::HashMap;
use std::convert::Infallible;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};
use async_trait::async_trait;
use bollard::container::LogOutput;
use bollard::errors::Error as DockerError;
use bollard::models::{
    ContainerCreateBody, ContainerMemoryStats, DeviceRequest, HostConfig, HostConfigLogConfig,
    Mount, MountType, ResourcesUlimits,
};
use bollard::query_parameters::{
    AttachContainerOptionsBuilder, CreateContainerOptionsBuilder, DataUsageOptions,
    DownloadFromContainerOptionsBuilder, InspectContainerOptions, ListContainersOptionsBuilder,
    RemoveContainerOptionsBuilder, StartContainerOptions, StatsOptions, WaitContainerOptions,
    WaitContainerOptionsBuilder,
};
use bollard::{BollardRequest, Docker};
use futures_util::{Stream, StreamExt, TryStreamExt};
use tempfile::TempDir;
use tokio::sync::{Mutex, RwLock, mpsc};
use tokio_util::io::{StreamReader, SyncIoBridge};
use tracing::{info, warn};

use super::disk::Disk;
use super::image::Image;
use super::shelf::Shelf;
use super::unpack::unpack;
use super::{MachineInfo, Outcome, Runner, Took};
use crate::job::{Limits, Needs, Program, UnitFile, WorkUnit};
use crate::machine::{Device, Machine};
use crate::quantity::Size;
use crate::results;
use crate::screen::{Screen, Writer};
use crate::settings::Settings;
use crate::store::Store;

/// Marks our containers, to find them again.
const OWNER_LABEL: &str = "mulo.node";
/// Changes every time the node starts, to tell our containers from those that a
/// crash has left behind.
const SESSION_LABEL: &str = "mulo.session";
/// How often a node that has just started looks again for the containers of a
/// crash, and how many times.
const LOOK_AGAIN_EVERY: Duration = Duration::from_secs(10);
const TIMES_TO_LOOK_AGAIN: u32 = 6;
/// The user "nobody", who owns nothing on this machine.
const NOBODY: &str = "65534:65534";
/// What a unit can read, each in a folder with this name.
const INPUTS: [&str; 3] = ["job", "in", "libraries"];
const MOST_PROCESSES: i64 = 512;
const SIZE_CHECK_INTERVAL: Duration = Duration::from_secs(2);
/// Docker looks at the memory of a unit once a second. If the unit ends before this,
/// that says too little.
const SECONDS_TO_MEASURE: f64 = 5.0;
/// How much of a unit's output is quoted when it fails.
const LAST_LINES: usize = 20;
/// What a program returns when the system killed it.
const KILLED: i64 = 137;
/// How Docker answers when it is told twice to remove a container.
const ALREADY_BEING_REMOVED: u16 = 409;
const ALREADY_GONE: u16 = 404;

pub struct DockerRunner {
    pub(super) docker: Docker,
    pub(super) store: Arc<Store>,
    /// Where the inputs of running units are laid out.
    pub(super) folder: PathBuf,
    /// The label of the containers created since the node has started.
    session: String,
    disk: Disk,
    images: HashMap<(String, Device), Image>,
    pub(super) shelf: Mutex<Shelf>,
    /// Once this is true, no container starts.
    closing: Arc<RwLock<bool>>,
}

/// A container that disappears, with everything it wrote, when dropped.
struct Container {
    docker: Docker,
    name: String,
}

/// What the program in a container prints, piece by piece and as soon as it does.
type Output = Pin<Box<dyn Stream<Item = Result<LogOutput, DockerError>> + Send>>;

impl DockerRunner {
    pub async fn start(
        node_folder: &Path,
        store: Arc<Store>,
        settings: &Settings,
        machine: &Machine,
    ) -> Result<DockerRunner> {
        let docker = connect().await?.with_request_modifier(ask_only_about_volumes);

        let folder = node_folder.join("units");
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder)?;

        let session = format!("{:016x}", rand::random::<u64>());
        let disk = Disk::new(docker.info().await?.docker_root_dir, node_folder);
        let (images, closing) = (HashMap::new(), Arc::default());
        let shelf = Mutex::new(Shelf::open(node_folder.join("libraries.json")));
        let mut runner =
            DockerRunner { docker, store, folder, session, disk, images, shelf, closing };
        runner.clean_up_after_a_crash().await?;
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
            "this machine has no image to run jobs in: build it with \"mulo prepare\""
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

    fn image(&self, name: &str, device: Device) -> Result<&Image> {
        self.images.get(&(name.to_owned(), device)).with_context(|| match device {
            Device::Cpu => format!("it has no approved image \"{name}\""),
            // Its owner may have got it, or what Docker needs to use it, only later.
            Device::Cuda => format!(
                "it has no image \"{name}\" for its GPU: its owner can build it with \"mulo \
                 prepare\""
            ),
        })
    }

    pub(super) async fn run_image(
        &self,
        image: &Image,
        unit: &WorkUnit,
        device: Device,
        screen: &Screen,
    ) -> Result<Outcome> {
        let (inputs, limits) = (self.empty_inputs()?, &unit.needs.limits);
        self.store.lay_out(&unit.files, inputs.path())?;
        let body = ContainerCreateBody {
            image: Some(image.id.clone()),
            cmd: Some(unit.run.clone()),
            env: Some(environment(unit, device, image)),
            host_config: Some(locked_down(limits, device, inputs.path())),
            ..Default::default()
        };
        let outcome = self.run_container(body, limits, results::MOST_FILES, screen).await?;
        if let Outcome::Finished { results, .. } = &outcome {
            let fault = results::check(results, limits.results)
                .and_then(|()| results::refuse_hidden_code(results, &self.store));
            if let Err(error) = fault {
                return Ok(Outcome::failed(format!("{error:#}")));
            }
        }
        Ok(outcome)
    }

    /// Creates a folder for each kind of input, with nothing inside.
    pub(super) fn empty_inputs(&self) -> Result<TempDir> {
        let inputs = tempfile::tempdir_in(&self.folder)?;
        for name in INPUTS {
            fs::create_dir(inputs.path().join(name))?;
        }
        Ok(inputs)
    }

    /// Runs a container to its end, unless it goes beyond its limits. The files
    /// that it writes are results, whatever they contain.
    pub(super) async fn run_container(
        &self,
        body: ContainerCreateBody,
        limits: &Limits,
        most_files: usize,
        screen: &Screen,
    ) -> Result<Outcome> {
        let (container, output) = self.start_container(body).await?;
        let (started, most_memory) = (Instant::now(), AtomicU64::new(0));
        let problem = tokio::select! {
            problem = container.run_to_the_end(limits, output, screen) => problem?,
            never = container.watch_memory(&most_memory) => match never {},
            () = tokio::time::sleep(limits.timeout.as_duration()) => {
                Some(Outcome::failed(format!(
                    "it was stopped after {}, the most it asked for",
                    limits.timeout
                )))
            }
            result = container.wait_until_it_writes(limits.results) => {
                result?;
                Some(Outcome::failed(format!(
                    "it was stopped because it wrote more than {}",
                    limits.results
                )))
            }
            full = self.disk.wait_until_almost_full() => {
                full?;
                bail!("the disk of this machine is almost full");
            }
        };
        if let Some(failure) = problem {
            return Ok(failure);
        }

        let seconds = started.elapsed().as_secs_f64();
        let is_known = seconds >= SECONDS_TO_MEASURE && most_memory.load(Ordering::Relaxed) > 0;
        let memory = is_known.then(|| Size(most_memory.into_inner()));
        Ok(match container.collect_files(&self.store, limits.results, most_files).await {
            Ok(results) => {
                Outcome::Finished { results, took: Took { seconds, memory, gpu_memory: None } }
            }
            Err(error) => Outcome::failed(format!("{error:#}")),
        })
    }

    /// Docker creates a container that it was asked for even if we stop
    /// listening. So this always goes on to the end, in a task of its own. If
    /// nobody wants the container by then, it is dropped and thus removed.
    async fn start_container(&self, body: ContainerCreateBody) -> Result<(Container, Output)> {
        let closing = self.closing.clone().read_owned().await;
        ensure!(!*closing, "the node is closing");
        let owner = (OWNER_LABEL.to_owned(), self.folder.display().to_string());
        let session = (SESSION_LABEL.to_owned(), self.session.clone());
        let body = ContainerCreateBody {
            user: Some(NOBODY.into()),
            labels: Some(HashMap::from([owner, session])),
            ..body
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
            // Before it starts, so that not even its first word is lost.
            let output = container.listen().await?;
            docker.start_container(&container.name, None::<StartContainerOptions>).await?;
            // Until here, a node that is closing waits for us.
            drop(closing);
            Ok((container, output))
        };
        tokio::spawn(start).await?
    }

    /// Removes the containers that a crash has left behind. Docker may still be
    /// creating one that the node asked for just before. Nobody sees it until
    /// it is there, so we look again for a while.
    async fn clean_up_after_a_crash(&self) -> Result<()> {
        let (docker, folder) = (self.docker.clone(), self.folder.clone());
        let session = self.session.clone();
        remove_containers(&docker, &folder, Some(&session)).await?;
        tokio::spawn(async move {
            for _ in 0..TIMES_TO_LOOK_AGAIN {
                tokio::time::sleep(LOOK_AGAIN_EVERY).await;
                if let Err(error) = remove_containers(&docker, &folder, Some(&session)).await {
                    warn!("could not look for the containers of a crash: {error:#}");
                }
            }
        });
        Ok(())
    }
}

#[async_trait]
impl Runner for DockerRunner {
    async fn run(&self, unit: &WorkUnit, device: Device, screen: &Screen) -> Result<Outcome> {
        self.run_image(self.image(&unit.needs.image, device)?, unit, device, screen).await
    }

    fn describe(&self, needs: &Needs, device: Device) -> Result<MachineInfo> {
        let image = self.image(&needs.image, device)?;
        if let Some(libraries) = &needs.libraries {
            libraries.check_python(image.python.as_deref())?;
        }
        let parts = if device == Device::Cpu { f64::from(needs.limits.cpus) } else { 1.0 };
        Ok(MachineInfo { device, kind: image.kind.clone(), speed: image.speed * parts })
    }

    async fn get_libraries(
        &self,
        job: &Program,
        output: mpsc::Sender<String>,
    ) -> Result<Vec<UnitFile>> {
        // Every image is there for the CPU too, even the one made for GPUs.
        let image = self.image(&job.image, Device::Cpu).map_err(|_| {
            anyhow!("this machine needs the image \"{}\" of the job too", job.image)
        })?;
        self.files_of(job, image, output).await
    }

    fn libraries_at_hand(&self, job: &Program) -> Option<Vec<UnitFile>> {
        let image = self.image(&job.image, Device::Cpu).ok()?;
        // While a job is getting its libraries, nobody else can look.
        self.shelf.try_lock().ok()?.find(&image.id, job, &self.store)
    }

    async fn stop_everything(&self) -> Result<()> {
        // This waits for the containers that are just being started.
        *self.closing.write().await = true;
        remove_containers(&self.docker, &self.folder, None).await
    }
}

/// What a unit can find out about itself.
fn environment(unit: &WorkUnit, device: Device, image: &Image) -> Vec<String> {
    let cpus = unit.needs.limits.cpus;
    let mut variables = vec![
        format!("MULO_UNIT={}", unit.unit),
        format!("MULO_UNITS={}", unit.units),
        format!("MULO_ROUND={}", unit.round),
        format!("MULO_SEED={}", unit.seed),
        format!("MULO_DEVICE={}", device.name()),
        // Libraries count the machine's processors, not those they may use.
        format!("OMP_NUM_THREADS={cpus}"),
        format!("MKL_NUM_THREADS={cpus}"),
    ];
    // Python looks here for the libraries that the job brings.
    variables.extend(image.python.iter().map(|name| format!("PYTHONUSERBASE=/libraries/{name}")));
    variables
}

/// Everything that a unit is not allowed to do.
pub(super) fn locked_down(limits: &Limits, device: Device, inputs: &Path) -> HostConfig {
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
    let mounts = INPUTS.map(read_only).into_iter().chain([results]).collect();
    let gpu = DeviceRequest {
        driver: Some("nvidia".into()),
        count: Some(-1),
        capabilities: Some(vec![vec!["gpu".into()]]),
        ..Default::default()
    };
    // A program that crashes leaves a copy of its memory. The system writes it on
    // the disk of our owner, outside of every other limit.
    let no_copy_of_its_memory =
        ResourcesUlimits { name: Some("core".into()), soft: Some(0), hard: Some(0) };
    HostConfig {
        network_mode: Some("none".into()),
        readonly_rootfs: Some(true),
        cap_drop: Some(vec!["ALL".into()]),
        security_opt: Some(vec!["no-new-privileges".into()]),
        pids_limit: Some(MOST_PROCESSES),
        ulimits: Some(vec![no_copy_of_its_memory]),
        nano_cpus: Some(i64::from(cpus) * 1_000_000_000),
        memory,
        // The same as the memory: a unit cannot use swap on top of it.
        memory_swap: memory,
        shm_size: Some(1 << 30),
        tmpfs: Some(HashMap::from([("/tmp".into(), "rw,noexec,nosuid,nodev,size=1g".into())])),
        mounts: Some(mounts),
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
    /// Hears all that its program prints from now on. Its log would only say it line by
    /// line, and a progress bar is a line that does not end until all is done.
    async fn listen(&self) -> Result<Output> {
        let options = AttachContainerOptionsBuilder::default().stream(true).stdout(true);
        let attached = self.docker.attach_container(&self.name, Some(options.stderr(true).build()));
        Ok(attached.await.context("cannot follow what a container prints")?.output)
    }

    /// Waits until the unit ends by itself. Returns how it has failed, if it has.
    async fn run_to_the_end(
        &self,
        limits: &Limits,
        output: Output,
        screen: &Screen,
    ) -> Result<Option<Outcome>> {
        copy(output, screen).await?;

        // This ends with an error when the program does, so we look at the
        // container instead.
        let _ = self.docker.wait_container(&self.name, None::<WaitContainerOptions>).next().await;
        let container =
            self.docker.inspect_container(&self.name, None::<InspectContainerOptions>).await?;
        let state = container.state.context("Docker did not say how the unit ended")?;
        let code = state.exit_code.context("Docker did not say how the unit ended")?;

        let quote = screen.last_lines(LAST_LINES).join("\n");
        Ok(match code {
            0 => None,
            KILLED => Some(Outcome::Failed {
                reason: format!(
                    "it was killed, most likely for using more than the {} of memory that it \
                     asked for",
                    limits.memory
                ),
                was_killed: true,
            }),
            _ if quote.is_empty() => {
                Some(Outcome::failed(format!("its program ended with error {code}")))
            }
            _ => Some(Outcome::failed(format!(
                "its program ended with error {code}, after printing:\n{quote}"
            ))),
        })
    }

    /// Keeps the most memory that the unit has held so far in `most`. If it holds more
    /// for less than a second, this may go unnoticed.
    async fn watch_memory(&self, most: &AtomicU64) -> Infallible {
        let samples = self.docker.stats(&self.name, None::<StatsOptions>);
        samples
            .for_each(async |sample| {
                let memory = sample.ok().and_then(|sample| memory_held(&sample.memory_stats?));
                most.fetch_max(memory.unwrap_or_default(), Ordering::Relaxed);
            })
            .await;
        // Docker has nothing more to say, but the unit may not have ended yet.
        std::future::pending().await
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
        // error.
        let volumes = usage
            .and_then(|usage| usage.items)
            .context("Docker does not tell how much a unit has written")?;
        let volume = volumes.iter().find(|item| item["Name"] == volume);
        volume.and_then(|item| item["UsageData"]["Size"].as_u64()).context("/out has disappeared")
    }

    async fn collect_files(
        &self,
        store: &Arc<Store>,
        limit: Size,
        most_files: usize,
    ) -> Result<Vec<UnitFile>> {
        let options = DownloadFromContainerOptionsBuilder::default().path("/out").build();
        let archive = self.docker.download_from_container(&self.name, Some(options));
        let archive = StreamReader::new(archive.map_err(io::Error::other).boxed());
        let archive = SyncIoBridge::new(archive);
        let store = store.clone();
        tokio::task::spawn_blocking(move || unpack(archive, &store, limit, most_files)).await?
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        let (docker, name) = (self.docker.clone(), std::mem::take(&mut self.name));
        tokio::spawn(async move { remove_container(&docker, &name).await });
    }
}

/// Shows what a program prints, until it ends. A program that prints has to wait for us, so
/// we never wait for whoever is looking at the screen.
async fn copy(mut output: Output, screen: &Screen) -> Result<()> {
    let mut writer = Writer::on(screen.clone());
    while let Some(piece) = output.next().await {
        match piece? {
            LogOutput::StdErr { message } => writer.write_error(&message),
            piece => writer.write(&piece.into_bytes()),
        }
    }
    writer.end();
    Ok(())
}

/// How much memory a container cannot do without. Linux also counts the files that
/// it has read or written lately, but gives that memory back when it is needed.
fn memory_held(memory: &ContainerMemoryStats) -> Option<u64> {
    let stats = memory.stats.as_ref()?;
    let files = stats.get("active_file")? + stats.get("inactive_file")?;
    memory.usage?.checked_sub(files)
}

/// Removes the containers of a node, whatever they are doing. Those of the
/// session to `spare` stay.
async fn remove_containers(docker: &Docker, folder: &Path, spare: Option<&str>) -> Result<()> {
    let ours = format!("{OWNER_LABEL}={}", folder.display());
    let options = ListContainersOptionsBuilder::default()
        .all(true)
        .filters(&HashMap::from([("label", vec![ours.as_str()])]))
        .build();
    for container in docker.list_containers(Some(options)).await? {
        let labels = container.labels.unwrap_or_default();
        let session = labels.get(SESSION_LABEL).map(String::as_str);
        if spare.is_none() || session != spare {
            let id = container.id.context("Docker listed a container without ID")?;
            remove_container(docker, &id).await;
        }
    }
    Ok(())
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

/// Finds the Docker of this machine, if it is one that we can use.
pub async fn connect() -> Result<Docker> {
    let docker = Docker::connect_with_defaults().context(
        "cannot find Docker: https://docs.docker.com/engine/install explains how to install it",
    )?;
    let answer = docker.version().await.context(
        "cannot reach Docker. Is it running? May your user use it? \
         https://docs.docker.com/engine/install/linux-postinstall explains how to allow it",
    )?;
    let version = answer.version.unwrap_or_default();
    ensure!(!is_too_old(&version), "Docker {version} is too old: update it to version 29 or newer");
    Ok(docker)
}

/// Before version 29, Docker does not tell how much a unit has written, and a
/// unit without that limit must not run.
fn is_too_old(version: &str) -> bool {
    let first = version.split('.').next().and_then(|number| number.parse::<u32>().ok());
    first.is_some_and(|number| number < 29)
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
    fn files_that_linux_keeps_at_hand_are_not_memory_that_a_unit_needs() {
        let sample = |usage, stats: &[(&str, u64)]| ContainerMemoryStats {
            usage: Some(usage),
            stats: Some(stats.iter().map(|(name, bytes)| (name.to_string(), *bytes)).collect()),
            ..Default::default()
        };
        let stats = [("anon", 314), ("file", 400), ("active_file", 100), ("inactive_file", 299)];
        assert_eq!(memory_held(&sample(715, &stats)), Some(316));
        // It may have ended while Docker was looking.
        assert_eq!(memory_held(&ContainerMemoryStats::default()), None);
        assert_eq!(memory_held(&sample(100, &stats)), None);
        // Older systems call them otherwise.
        assert_eq!(memory_held(&sample(715, &[("rss", 314), ("cache", 400)])), None);
    }

    #[test]
    fn a_unit_starts_with_every_restriction_in_place() {
        let limits = Limits { cpus: 3, memory: Size::gigabytes(2), ..Default::default() };
        let config = locked_down(&limits, Device::Cpu, Path::new("/inputs"));

        assert_eq!(config.network_mode.as_deref(), Some("none"));
        assert_eq!(config.readonly_rootfs, Some(true));
        assert_eq!(config.cap_drop, Some(vec!["ALL".to_owned()]));
        assert_eq!(config.security_opt, Some(vec!["no-new-privileges".to_owned()]));
        assert_eq!(config.pids_limit, Some(512));
        let ulimits = config.ulimits.unwrap();
        assert!(ulimits.iter().any(|limit| {
            limit.name.as_deref() == Some("core") && (limit.soft, limit.hard) == (Some(0), Some(0))
        }));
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

    #[test]
    fn a_docker_that_is_too_old_is_refused() {
        for version in ["20.10.24", "28.5.2"] {
            assert!(is_too_old(version), "{version}");
        }
        // Whoever builds Docker for a system can call it as they like.
        for version in ["29.0.0", "30.1.0-rc.1", "master"] {
            assert!(!is_too_old(version), "{version}");
        }
    }
}
