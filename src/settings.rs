//! What the owner of this node has decided to lend.
//!
//! The settings are a small text file in the node's folder. `mulo share`
//! changes them, and they can also be edited by hand.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::machine::{Device, Machine};
use crate::quantity::{Size, TimeSpan};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// How other owners see this node.
    pub name: String,
    pub cpus: u32,
    pub memory: Size,
    pub gpu: bool,
    /// The longest that one work unit may take.
    pub longest_unit: TimeSpan,
    /// How much disk space the files of jobs may take.
    pub cache: Size,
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

impl Settings {
    /// Reads the settings, or writes the default ones the first time.
    pub fn load(folder: &Path) -> Result<Settings> {
        let path = folder.join("settings.toml");
        if !path.exists() {
            let settings = Settings::default_for(&Machine::inspect());
            settings.save(folder)?;
            return Ok(settings);
        }
        let text = fs::read_to_string(&path)?;
        toml::from_str(&text).with_context(|| format!("there is a mistake in {}", path.display()))
    }

    pub fn save(&self, folder: &Path) -> Result<()> {
        let path = folder.join("settings.toml");
        fs::write(&path, toml::to_string_pretty(self)?)
            .with_context(|| format!("cannot write {}", path.display()))
    }

    /// Lends half of the machine, so that its owner can keep using it.
    fn default_for(machine: &Machine) -> Settings {
        let host_name = fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
        let torch = ImageVariants { cpu: "mulo/torch:cpu".into(), cuda: "mulo/torch:cuda".into() };
        Settings {
            name: host_name.trim().to_owned(),
            cpus: (machine.cpus / 2).max(1),
            memory: Size::gigabytes((machine.memory.0 >> 31).max(1)),
            gpu: machine.gpu.is_ok(),
            longest_unit: TimeSpan::minutes(60),
            cache: Size::gigabytes(10),
            images: BTreeMap::from([("torch".into(), torch)]),
        }
    }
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
    use super::*;

    #[test]
    fn settings_are_read_back_as_they_were_saved() {
        let folder = tempfile::tempdir().unwrap();
        let mut settings = Settings::load(folder.path()).unwrap();
        settings.cpus = 3;
        settings.save(folder.path()).unwrap();
        assert_eq!(Settings::load(folder.path()).unwrap(), settings);
    }
}
