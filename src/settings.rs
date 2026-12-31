//! What the owner of this node has decided to lend.
//!
//! The settings are a small text file in the node's folder. `mulo share`
//! changes them, and they can also be edited by hand.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Local};
use clap::Args;
use serde::{Deserialize, Serialize};

use crate::availability::{Availability, LONGEST_NOTICE};
use crate::files;
use crate::libraries::LibraryName;
use crate::load::Detail;
use crate::machine::{Device, Machine};
use crate::own_command::OwnCommand;
use crate::quantity::{Alone, Hours, Size, TimeSpan, count};

/// Two weeks. Whoever does not come back for so long may never do.
const LONGEST_TIME_ALONE: TimeSpan = TimeSpan::minutes(14 * 24 * 60);

/// The images that `mulo prepare` builds. Jobs call them "torch".
pub const CPU_IMAGE: &str = "mulo/torch:cpu";
pub const CUDA_IMAGE: &str = "mulo/torch:cuda";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// How other owners see this node.
    pub name: String,
    pub cpus: u32,
    pub memory: Size,
    pub gpu: bool,
    /// When others may use this machine. Our own jobs run at any time.
    #[serde(default)]
    pub hours: Hours,
    /// When the machine goes back to its owner alone, until they choose its
    /// hours again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_at: Option<DateTime<Local>>,
    /// Whether others may use this machine even while it runs on its battery.
    #[serde(default)]
    pub on_battery: bool,
    /// Whether others may wake this machine when they have a job for it.
    #[serde(default)]
    pub wake: bool,
    /// The longest that one work unit may take.
    pub longest_unit: TimeSpan,
    /// For how long to go on with a training whose requester is away.
    #[serde(default = "a_day")]
    pub alone: Alone,
    /// How much disk space the files of jobs may take.
    pub cache: Size,
    /// The libraries that the jobs of others may bring, with all those that
    /// they need. Our own jobs may bring any.
    #[serde(default)]
    pub libraries: BTreeSet<LibraryName>,
    /// What others cannot know about how busy this machine is.
    #[serde(default)]
    pub hidden: BTreeSet<Detail>,
    /// What to run when a job ends, if our owner has chosen it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify: Option<OwnCommand>,
    /// The images that jobs may use. A job can only name one of these: it
    /// cannot bring its own.
    pub images: BTreeMap<String, ImageVariants>,
}

/// The local Docker images behind a name, for machines with and without a GPU.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageVariants {
    pub cpu: String,
    pub cuda: String,
}

/// What `mulo share` can change. Whatever is not mentioned stays as it is.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Args)]
#[serde(default, deny_unknown_fields)]
pub struct Changes {
    /// How many CPUs to lend
    #[arg(long, value_name = "COUNT")]
    pub cpus: Option<u32>,
    /// How much memory to lend, such as 8GB
    #[arg(long, value_name = "SIZE")]
    pub memory: Option<Size>,
    /// Lend the GPU
    #[arg(long, conflicts_with = "no_gpu")]
    pub gpu: bool,
    /// Do not lend the GPU
    #[arg(long)]
    pub no_gpu: bool,
    /// When others may use this machine: always, never, or hours such as 22-8
    #[arg(long)]
    pub hours: Option<Hours>,
    /// Take the machine back after this time, such as 10m. What others run
    /// then stops
    #[arg(long, value_name = "TIME")]
    pub stop_in: Option<TimeSpan>,
    /// Lend a laptop even while it runs on its battery
    #[arg(long, conflicts_with = "only_plugged_in")]
    pub on_battery: bool,
    /// Lend a laptop only while it is plugged in
    #[arg(long)]
    pub only_plugged_in: bool,
    /// Let others wake this machine when they have a job for it
    #[arg(long, conflicts_with = "no_wake")]
    pub wake: bool,
    /// Do not let others wake it
    #[arg(long)]
    pub no_wake: bool,
    /// The longest that one work unit may take, such as 1h
    #[arg(long, value_name = "TIME")]
    pub longest: Option<TimeSpan>,
    /// How long to go on with a training while the machine that sent it is
    /// away: a time such as 24h, or never
    #[arg(long, value_name = "TIME")]
    pub alone: Option<Alone>,
    /// How much disk space the files of jobs may take, such as 10GB
    #[arg(long, value_name = "SIZE")]
    pub cache: Option<Size>,
    /// Let the jobs of others bring these libraries, such as timm, with all
    /// those that they need
    #[arg(long, value_name = "LIBRARY", num_args = 1..)]
    pub allow: Vec<LibraryName>,
    /// No longer let them bring these libraries
    #[arg(long, value_name = "LIBRARY", num_args = 1..)]
    pub forbid: Vec<LibraryName>,
    /// Hide these details from others, who can see how busy this machine is
    #[arg(long, value_name = "DETAIL", num_args = 1..)]
    pub hide: Vec<Detail>,
    /// Tell them to others again
    #[arg(long, value_name = "DETAIL", num_args = 1..)]
    pub tell: Vec<Detail>,
}

impl Settings {
    /// Reads the settings, or writes the default ones the first time.
    pub fn load(folder: &Path) -> Result<Settings> {
        let path = folder.join("settings.toml");
        if !path.exists() {
            let settings = Settings::default_for(&Machine::inspect());
            settings.save(folder)?;
            return Ok(settings);
        }
        let read = || anyhow::Ok(toml::from_str(&fs::read_to_string(&path)?)?);
        read().with_context(|| {
            format!(
                "there is a mistake in {}: correct it, or delete it to go back to the usual \
                 settings",
                path.display()
            )
        })
    }

    pub fn save(&self, folder: &Path) -> Result<()> {
        files::write(&folder.join("settings.toml"), toml::to_string_pretty(self)?.as_bytes())
    }

    /// Lends half of the machine, so that its owner can keep using it.
    fn default_for(machine: &Machine) -> Settings {
        let host_name = fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
        let torch = ImageVariants { cpu: CPU_IMAGE.into(), cuda: CUDA_IMAGE.into() };
        Settings {
            name: host_name.trim().to_owned(),
            cpus: (machine.cpus / 2).max(1),
            memory: Size::gigabytes((machine.memory.0 >> 31).max(1)),
            gpu: machine.gpu.is_ok(),
            hours: Hours::Always,
            stop_at: None,
            on_battery: false,
            wake: false,
            longest_unit: TimeSpan::minutes(60),
            alone: a_day(),
            cache: Size::gigabytes(10),
            libraries: BTreeSet::new(),
            hidden: BTreeSet::new(),
            notify: None,
            images: BTreeMap::from([("torch".into(), torch)]),
        }
    }

    /// Changes what the owner lends, if this machine has that much.
    pub fn change(&mut self, changes: &Changes, machine: &Machine) -> Result<()> {
        // Our own jobs have the same limits, so with a zero they could not run.
        let is_zero = changes.cpus == Some(0)
            || changes.memory == Some(Size(0))
            || changes.longest == Some(TimeSpan(0))
            || changes.cache == Some(Size(0));
        ensure!(!is_zero, "to lend nothing to others, use \"--hours never\"");

        if let Some(cpus) = changes.cpus {
            let all = count(machine.cpus, "CPU");
            ensure!(cpus <= machine.cpus, "this machine has only {all}");
            self.cpus = cpus;
        }
        if let Some(memory) = changes.memory {
            ensure!(
                memory <= machine.memory,
                "this machine has only {}GB of memory",
                machine.memory.0 >> 30
            );
            self.memory = memory;
        }
        if changes.gpu
            && let Err(reason) = &machine.gpu
        {
            bail!("this machine cannot lend a GPU: {reason:#}");
        }
        self.gpu = (self.gpu || changes.gpu) && !changes.no_gpu;
        if let Some(hours) = changes.hours {
            (self.hours, self.stop_at) = (hours, None);
        }
        if let Some(time) = changes.stop_in {
            self.stop_in(time)?;
        }
        let is_about_battery = changes.on_battery || changes.only_plugged_in;
        ensure!(machine.has_battery || !is_about_battery, "this machine has no battery");
        self.on_battery = (self.on_battery || changes.on_battery) && !changes.only_plugged_in;
        self.wake = (self.wake || changes.wake) && !changes.no_wake;
        self.longest_unit = changes.longest.unwrap_or(self.longest_unit);
        if let Some(alone) = changes.alone {
            let is_too_long = matches!(alone, Alone::For(time) if time > LONGEST_TIME_ALONE);
            ensure!(!is_too_long, "\"--alone\" can be {LONGEST_TIME_ALONE} at most");
            self.alone = alone;
        }
        self.cache = changes.cache.unwrap_or(self.cache);
        self.libraries.retain(|name| !changes.forbid.contains(name));
        self.libraries.extend(changes.allow.iter().cloned());
        self.hidden.retain(|detail| !changes.tell.contains(detail));
        self.hidden.extend(&changes.hide);
        Ok(())
    }

    fn stop_in(&mut self, time: TimeSpan) -> Result<()> {
        ensure!(time <= LONGEST_NOTICE, "\"--stop-in\" can be {LONGEST_NOTICE} at most");
        ensure!(
            self.availability() != Availability::NotNow,
            "others cannot use this machine now, so there is nothing to stop: to lend it for some \
             time, add \"--hours always\""
        );
        self.stop_at = Some(Local::now() + time.as_duration());
        Ok(())
    }

    /// Whether others may use this machine while it is plugged in, and until when.
    fn availability(&self) -> Availability {
        Availability::at(Local::now(), self.hours, self.stop_at)
    }

    /// The same settings, without what the machine does not have now. It may be
    /// another one than when its owner chose them.
    pub fn possible_on(mut self, machine: &Machine) -> Settings {
        self.gpu &= machine.gpu.is_ok();
        self.cpus = self.cpus.min(machine.cpus);
        if self.memory > machine.memory {
            self.memory = Size::gigabytes((machine.memory.0 >> 30).max(1));
        }
        self
    }
}

fn a_day() -> Alone {
    Alone::For(TimeSpan::minutes(24 * 60))
}

impl ImageVariants {
    pub fn for_device(&self, device: Device) -> &str {
        match device {
            Device::Cpu => &self.cpu,
            Device::Cuda => &self.cuda,
        }
    }
}

#[cfg(test)]
mod tests {
    use anyhow::anyhow;

    use super::*;
    use crate::job::{Limits, Manifest};
    use crate::machine::Gpu;

    #[test]
    fn settings_are_read_back_as_they_were_saved() {
        let folder = tempfile::tempdir().unwrap();
        let mut settings = Settings::load(folder.path()).unwrap();
        settings.cpus = 3;
        settings.on_battery = true;
        settings.wake = true;
        settings.alone = Alone::Never;
        settings.libraries = ["timm".parse().unwrap()].into();
        settings.hidden = [Detail::Units].into();
        settings.notify =
            Some(OwnCommand { command: "echo 'a \"b\"'".into(), for_others_too: true });
        settings.save(folder.path()).unwrap();
        assert_eq!(Settings::load(folder.path()).unwrap(), settings);
    }

    #[test]
    fn a_mistake_in_the_settings_says_where_it_is_and_what_to_do() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("settings.toml");
        for text in [b"cpus = many".as_slice(), b"", b"\xff\xff"] {
            fs::write(&path, text).unwrap();
            let error = Settings::load(folder.path()).unwrap_err().to_string();
            assert!(error.contains("settings.toml: correct it, or delete it"), "{error}");
        }
    }

    fn machine() -> Machine {
        Machine {
            processor: "test".into(),
            cpus: 8,
            memory: Size::gigabytes(16),
            gpu: Err(anyhow!("no NVIDIA GPU found")),
            has_battery: true,
        }
    }

    /// Otherwise the first job of whoever has such a laptop would wait forever.
    #[test]
    fn a_common_laptop_lends_enough_for_the_examples_and_for_jobs_that_say_nothing() {
        // Linux keeps a part of the 8 GB for itself.
        let laptop = Machine { cpus: 4, memory: Size(7700 << 20), ..machine() };
        let lent = Settings::default_for(&laptop);
        let project = Path::new(env!("CARGO_MANIFEST_DIR"));
        let limits = |example| {
            let path = project.join(format!("examples/{example}.toml"));
            Manifest::read(&path).unwrap().limits
        };
        let unet = ["unet/draw", "unet/train", "unet/infer", "unet/sweep"].map(limits);
        let others = [limits("yolo/train"), limits("new/job"), Limits::default()];
        for needed in unet.into_iter().chain(others) {
            assert!(needed.cpus <= lent.cpus && needed.memory <= lent.memory, "{needed:?}");
        }
    }

    #[test]
    fn whoever_has_not_chosen_goes_on_alone_for_a_day() {
        let folder = tempfile::tempdir().unwrap();
        let mut settings = Settings::load(folder.path()).unwrap();
        // The first versions of Mulo did not write it.
        let text = toml::to_string(&settings).unwrap().replace("alone = \"24h\"\n", "");
        assert!(!text.contains("alone"), "{text}");
        fs::write(folder.path().join("settings.toml"), text).unwrap();
        assert_eq!(Settings::load(folder.path()).unwrap().alone.to_string(), "24h");

        let share =
            |alone: &str| Changes { alone: Some(alone.parse().unwrap()), ..Changes::default() };
        settings.change(&share("336h"), &machine()).unwrap();
        let error = settings.change(&share("337h"), &machine()).unwrap_err().to_string();
        assert_eq!(error, "\"--alone\" can be 336h at most");
        assert_eq!(settings.alone.to_string(), "336h");
    }

    #[test]
    fn an_owner_allows_and_forbids_one_library_at_a_time() {
        let mut settings = Settings::default_for(&machine());
        assert!(settings.libraries.is_empty(), "nothing is allowed until its owner says so");
        let names = |names: &[&str]| names.iter().map(|name| name.parse().unwrap()).collect();
        let steps: [(&[&str], &[&str], &[&str]); 3] = [
            (&["timm", "Einops"], &[], &["einops", "timm"]),
            (&["transformers"], &["einops"], &["timm", "transformers"]),
            (&[], &["Timm", "unknown"], &["transformers"]),
        ];
        for (allow, forbid, expected) in steps {
            let changes =
                Changes { allow: names(allow), forbid: names(forbid), ..Default::default() };
            settings.change(&changes, &machine()).unwrap();
            let allowed: Vec<_> = settings.libraries.iter().map(ToString::to_string).collect();
            assert_eq!(allowed, expected);
        }
    }

    #[test]
    fn an_owner_tells_everything_until_they_hide_something() {
        let mut settings = Settings::default_for(&machine());
        assert!(settings.hidden.is_empty());
        let steps: [(&[Detail], &[Detail], &[Detail]); 4] = [
            (&[Detail::Units, Detail::Gpu], &[], &[Detail::Gpu, Detail::Units]),
            (&[], &[Detail::Gpu, Detail::Memory], &[Detail::Units]),
            (&[], &[], &[Detail::Units]),
            // Whoever says both has made a mistake that must not reveal anything.
            (&[Detail::Memory], &[Detail::Memory, Detail::Units], &[Detail::Memory]),
        ];
        for (hide, tell, expected) in steps {
            let changes = Changes { hide: hide.into(), tell: tell.into(), ..Default::default() };
            settings.change(&changes, &machine()).unwrap();
            assert_eq!(settings.hidden, expected.iter().copied().collect());
        }
    }

    #[test]
    fn a_machine_that_was_taken_back_is_lent_again_only_if_its_owner_says_so() {
        let machine = machine();
        let mut settings = Settings::default_for(&machine);
        let stop_in = |text: &str| Changes { stop_in: text.parse().ok(), ..Default::default() };
        let hours = |text: &str| Changes { hours: text.parse().ok(), ..Default::default() };

        settings.change(&stop_in("10m"), &machine).unwrap();
        assert!(matches!(settings.availability(), Availability::Until(_)));
        settings.change(&stop_in("0s"), &machine).unwrap();
        settings.change(&Changes { cpus: Some(1), ..Default::default() }, &machine).unwrap();
        assert_eq!(settings.availability(), Availability::NotNow);

        let error = settings.change(&stop_in("10m"), &machine).unwrap_err().to_string();
        assert!(error.contains("add \"--hours always\""), "{error}");
        settings.change(&hours("always"), &machine).unwrap();
        assert_eq!(settings.availability(), Availability::Always);

        let for_two_hours = Changes { stop_in: stop_in("2h").stop_in, ..hours("always") };
        settings.change(&for_two_hours, &machine).unwrap();
        assert!(matches!(settings.availability(), Availability::Until(_)));
        assert!(settings.change(&stop_in("25h"), &machine).is_err());
    }

    #[test]
    fn an_owner_changes_only_what_is_mentioned_and_cannot_lend_what_is_not_there() {
        let machine = machine();
        let mut settings = Settings::default_for(&machine);
        let night = Changes { hours: Some("22-8".parse().unwrap()), ..Default::default() };
        settings.change(&night, &machine).unwrap();
        assert_eq!((settings.cpus, settings.hours.to_string()), (4, "22-8".to_owned()));

        let too_much = [
            Changes { cpus: Some(16), ..Default::default() },
            Changes { memory: Some(Size::gigabytes(64)), ..Default::default() },
            Changes { gpu: true, ..Default::default() },
        ];
        for changes in too_much {
            assert!(settings.change(&changes, &machine).is_err(), "{changes:?}");
        }

        let nothing = [
            Changes { cpus: Some(0), ..Default::default() },
            Changes { memory: Some(Size(0)), ..Default::default() },
            Changes { longest: Some(TimeSpan(0)), ..Default::default() },
            Changes { cache: Some(Size(0)), ..Default::default() },
        ];
        for changes in nothing {
            let error = settings.change(&changes, &machine).unwrap_err();
            assert!(error.to_string().contains("--hours never"), "{changes:?}");
        }
    }

    #[test]
    fn a_node_that_moves_to_a_smaller_computer_lends_what_there_is() {
        let gpu = Gpu { name: "RTX 4090".into(), driver: "580".into(), memory: None };
        let large = Machine { gpu: Ok(gpu), ..machine() };
        let small = Machine { cpus: 2, memory: Size(7700 << 20), ..machine() };
        let everything =
            Changes { cpus: Some(8), memory: Some(large.memory), ..Default::default() };
        let mut settings = Settings::default_for(&large);
        settings.change(&everything, &large).unwrap();
        assert_eq!(settings.clone().possible_on(&large), settings);
        let lent = settings.possible_on(&small);
        assert_eq!((lent.cpus, lent.memory, lent.gpu), (2, Size::gigabytes(7), false));
    }

    #[test]
    fn a_laptop_is_lent_on_its_battery_only_if_its_owner_says_so() {
        let machine = machine();
        let mut settings = Settings::default_for(&machine);
        assert!(!settings.on_battery);
        let on_battery = Changes { on_battery: true, ..Default::default() };
        let only_plugged_in = Changes { only_plugged_in: true, ..Default::default() };
        let steps = [(&on_battery, true), (&Changes::default(), true), (&only_plugged_in, false)];
        for (changes, expected) in steps {
            settings.change(changes, &machine).unwrap();
            assert_eq!(settings.on_battery, expected, "{changes:?}");
        }

        let desktop = Machine { has_battery: false, ..machine };
        for changes in [on_battery, only_plugged_in] {
            let error = settings.change(&changes, &desktop).unwrap_err();
            assert_eq!(error.to_string(), "this machine has no battery");
        }
    }
}
