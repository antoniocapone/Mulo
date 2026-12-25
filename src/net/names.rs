//! What a node may be called.
//!
//! Each node says its own name to those that it is connected with, as
//! `introductions.rs` explains. What discovery hears proves nothing, so it only
//! names strangers.

use anyhow::{Result, ensure};

use super::{NodeId, fingerprint};
use crate::runner::printable;

const LONGEST_NAME: usize = 40;

/// Names are chosen by other people, so they may hold anything, or nothing.
pub fn clean(name: &str, id: NodeId) -> String {
    let name: String = printable(name).trim().chars().take(LONGEST_NAME).collect();
    if name.is_empty() { fingerprint(id) } else { name }
}

/// Checks the name that our owner wants to give to this machine.
pub fn check(name: &str) -> Result<String> {
    let name = printable(name).trim().to_owned();
    ensure!(!name.is_empty(), "write a name that others can read, such as \"office pc\"");
    let length = name.chars().count();
    ensure!(
        length <= LONGEST_NAME,
        "this name has {length} characters: write one with {LONGEST_NAME} at most"
    );
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::round::tests::someone;

    #[test]
    fn a_node_without_a_name_is_called_by_its_fingerprint() {
        let id = someone(1);
        assert_eq!(clean("laptop", id), "laptop");
        assert_eq!(clean("", id), fingerprint(id));
        assert_eq!(clean(" \n ", id), fingerprint(id));
    }

    #[test]
    fn an_owner_hears_what_is_wrong_with_a_name() {
        assert_eq!(check(" office pc\n").unwrap(), "office pc");
        assert_eq!(check(&"è".repeat(40)).unwrap().len(), 80);
        let too_long = check(&"è".repeat(41)).unwrap_err().to_string();
        assert!(too_long.contains("has 41 characters: write one with 40 at most"), "{too_long}");
        for nothing in ["", " \t", "\x1b"] {
            assert!(check(nothing).unwrap_err().to_string().contains("such as"), "{nothing:?}");
        }
    }
}
