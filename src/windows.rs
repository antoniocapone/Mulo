//! What is different if the Linux of this node runs inside Windows.
//!
//! Windows can have a Linux inside, called WSL2, where Mulo works as on any
//! other. But the browser and the desktop that our owner sees belong to
//! Windows, and so does the driver of the GPU. `docs/windows.md` tells our owner
//! how to use Mulo there.

use std::fs;
use std::path::Path;

use tokio::process::Command;

/// Shows which GPU there is. It comes with the driver, so Windows puts it here
/// and not among the other programs.
pub const NVIDIA_SMI: &str = "/usr/lib/wsl/lib/nvidia-smi";

/// Whether there is Windows around this Linux.
pub fn is_around_us() -> bool {
    let kernel = fs::read_to_string("/proc/sys/kernel/osrelease");
    kernel.is_ok_and(|name| is_made_for_windows(&name))
}

/// The kernel is made by Microsoft, and its name says so. For example, it is
/// `6.6.87.2-microsoft-standard-WSL2`.
fn is_made_for_windows(kernel: &str) -> bool {
    kernel.to_lowercase().contains("microsoft")
}

/// Opens a folder or the address of a page in the programs of Windows. Linux
/// can start them like its own.
pub fn opener(what: &str) -> Command {
    if Path::new(what).is_dir() {
        // Windows has another name for each of our folders, except for the one
        // where a program starts.
        let mut command = Command::new("explorer.exe");
        command.arg(".").current_dir(what);
        command
    } else {
        let mut command = Command::new("rundll32.exe");
        command.args(["url.dll,FileProtocolHandler", what]);
        command
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_name_of_the_kernel_says_whether_there_is_windows() {
        let inside = ["6.6.87.2-microsoft-standard-WSL2", "4.4.0-19041-Microsoft"];
        assert!(inside.into_iter().all(is_made_for_windows));
        let elsewhere = ["6.8.0-51-generic", "7.3.9-1-cachyos", "6.12.9-amd64"];
        assert!(!elsewhere.into_iter().any(is_made_for_windows));
    }

    #[test]
    fn windows_opens_pages_and_folders() {
        let page = "http://127.0.0.1:47600/#code=0123";
        let opener = opener(page).into_std();
        assert_eq!(opener.get_program(), "rundll32.exe");
        assert_eq!(opener.get_args().last().unwrap(), page);

        let folder = tempfile::tempdir().unwrap();
        let opener = super::opener(folder.path().to_str().unwrap()).into_std();
        assert_eq!(opener.get_program(), "explorer.exe");
        assert_eq!(opener.get_current_dir(), Some(folder.path()));
    }
}
