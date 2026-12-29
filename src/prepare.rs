//! Builds the image that jobs run in.
//!
//! The recipe is inside this program, so whoever has only the program needs
//! nothing else. Building the image downloads PyTorch from the Internet. A node
//! never does this by itself: it takes a command of its owner.

use std::process::Stdio;

use anyhow::{Context, Result, bail, ensure};
use bollard::query_parameters::InspectImageOptions;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::machine::{self, Machine};
use crate::runner::docker;
use crate::settings::{CPU_IMAGE, CUDA_IMAGE};

const RECIPE: &str = include_str!("../images/torch/Dockerfile");

/// One of the images that the recipe can make.
#[derive(Debug, PartialEq)]
struct Variant {
    tag: &'static str,
    /// What the recipe needs to know.
    arguments: &'static [&'static str],
    download: &'static str,
}

const FOR_PROCESSORS: Variant = Variant { tag: CPU_IMAGE, arguments: &[], download: "300 MB" };
const FOR_GPUS: Variant =
    Variant { tag: CUDA_IMAGE, arguments: &["DEVICE=cu132"], download: "3 GB" };
/// CUDA 13 dropped the GTX 10 series and older cards, and drivers before 580.
const FOR_OLDER_GPUS: Variant =
    Variant { tag: CUDA_IMAGE, arguments: &["DEVICE=cu126", "TORCH=2.14.1"], download: "3 GB" };

/// Builds the image that suits this machine. If it is already there, this takes
/// a second.
pub async fn build_image() -> Result<()> {
    docker::connect().await?;
    let for_the_gpu = Machine::inspect().gpu.and_then(|gpu| {
        let variant = variant_for(&machine::ask_gpu("driver_version,compute_cap")?)?;
        Ok((variant, format!("the {}", gpu.name)))
    });
    // Without a GPU to lend, there are still the processors.
    let (variant, device) =
        for_the_gpu.unwrap_or_else(|reason| (&FOR_PROCESSORS, format!("processors ({reason:#})")));
    println!("Building the image that jobs run in, for {device}.");
    println!("The first time, this downloads {} and takes some minutes.\n", variant.download);
    build(variant).await
}

/// Builds the image if there is none yet. One that the owner has changed stays
/// as it is.
pub async fn build_image_if_missing() -> Result<()> {
    let docker = docker::connect().await?;
    for tag in [CPU_IMAGE, CUDA_IMAGE] {
        if docker.inspect_image(tag, None::<InspectImageOptions>).await.is_ok() {
            return Ok(());
        }
    }
    build_image().await
}

/// Which image suits a GPU, by the version of its driver and what it can
/// compute, such as `580.95.05, 8.6`.
fn variant_for(gpu: &str) -> Result<&'static Variant> {
    let numbers = gpu.split_once(", ").and_then(|(driver, ability)| {
        let driver: u32 = driver.split('.').next()?.parse().ok()?;
        Some((driver, ability.parse::<f64>().ok()?))
    });
    match numbers {
        Some((580.., ability)) if ability >= 7.5 => Ok(&FOR_GPUS),
        // This one does not know the RTX 50 series and newer cards.
        Some((525.., ability)) if ability < 10.0 => Ok(&FOR_OLDER_GPUS),
        _ => bail!("the driver of the GPU is too old for PyTorch: update it to version 580"),
    }
}

async fn build(variant: &Variant) -> Result<()> {
    let mut command = Command::new("docker");
    command.args(["build", "--tag", variant.tag]);
    command.args(variant.arguments.iter().flat_map(|argument| ["--build-arg", argument]));
    // Otherwise Docker writes the time in the image, and building it again
    // would give another one.
    command.env("BUILDX_NO_DEFAULT_ATTESTATIONS", "1");
    let mut docker = command
        .arg("-")
        .stdin(Stdio::piped())
        .spawn()
        .context("cannot find the command \"docker\"")?;
    let mut input = docker.stdin.take().context("cannot give the recipe to Docker")?;
    input.write_all(RECIPE.as_bytes()).await?;
    // The recipe is over.
    drop(input);
    ensure!(docker.wait().await?.success(), "Docker could not build the image: see above");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_gpu_gets_the_image_that_it_can_use() {
        let rtx_3060 = "580.95.05, 8.6";
        let gtx_1650 = "590.44.01, 7.5";
        let gtx_1080 = "580.95.05, 6.1";
        let rtx_3060_with_an_old_driver = "535.274.02, 8.6";
        for gpu in [rtx_3060, gtx_1650] {
            assert_eq!(variant_for(gpu).unwrap(), &FOR_GPUS, "{gpu}");
        }
        for gpu in [gtx_1080, rtx_3060_with_an_old_driver] {
            assert_eq!(variant_for(gpu).unwrap(), &FOR_OLDER_GPUS, "{gpu}");
        }
    }

    #[test]
    fn a_driver_that_is_too_old_is_reported() {
        let rtx_5070 = "570.211.01, 12.0";
        let rtx_3060 = "470.256.02, 8.6";
        for gpu in [rtx_5070, rtx_3060, "[N/A], [N/A]", ""] {
            let error = variant_for(gpu).unwrap_err().to_string();
            assert!(error.contains("update it to version 580"), "{gpu}");
        }
    }

    #[test]
    fn the_recipe_knows_what_we_tell_it() {
        for variant in [&FOR_PROCESSORS, &FOR_GPUS, &FOR_OLDER_GPUS] {
            for argument in variant.arguments {
                let (name, _) = argument.split_once('=').unwrap();
                assert!(RECIPE.contains(&format!("\nARG {name}=")), "{argument}");
            }
        }
    }
}
