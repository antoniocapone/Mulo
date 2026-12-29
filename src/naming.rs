//! Which machine our owner means, and what they call it.
//!
//! Others choose the names of their machines, so two of them may have the same
//! one. Our owner can give a machine a nickname, which nobody else sees.

use std::collections::BTreeSet;
use std::iter;

use anyhow::{Result, bail, ensure};

use crate::net::{NodeId, fingerprint, names};
use crate::node::Node;

/// A machine that our owner can name: this one, or one that we trust.
struct Known {
    id: NodeId,
    /// What our owner calls it.
    name: String,
    /// What it calls itself.
    own_name: String,
}

fn known_to(node: &Node) -> Result<Vec<Known>> {
    let us = Known { id: node.id, name: node.name(), own_name: node.name() };
    let others = node.ledger.trusted_nodes()?.into_iter().map(|other| Known {
        id: other.id,
        name: other.name().to_owned(),
        own_name: other.own_name,
    });
    Ok(iter::once(us).chain(others).collect())
}

/// Finds the machines that our owner has chosen for a job.
pub fn find_workers(node: &Node, chosen: &[String]) -> Result<BTreeSet<NodeId>> {
    let known = known_to(node)?;
    chosen.iter().map(|text| find(text, &known)).collect()
}

/// Gives another machine a nickname, or takes it back. Returns what this changes
/// for our owner.
pub fn give_nickname(node: &Node, machine: &str, nickname: Option<&str>) -> Result<String> {
    let known = known_to(node)?;
    let id = find(machine, &known)?;
    ensure!(id != node.id, "this is your own machine: \"mulo rename\" changes what it is called");
    let nickname = nickname.map(names::check).transpose()?;
    if let Some(nickname) = &nickname {
        let is_theirs = |name: &str| name.eq_ignore_ascii_case(nickname);
        let mut others = known.iter().filter(|other| other.id != id);
        ensure!(
            !others.any(|other| is_theirs(&other.name) || is_theirs(&other.own_name)),
            "another machine is called \"{nickname}\" already: choose something else"
        );
    }
    let before = node.name_of(id);
    node.ledger.give_nickname(id, nickname.as_deref())?;
    let now = node.name_of(id);
    Ok(match nickname {
        Some(_) => format!("You see {before} as \"{now}\" from now on, and only you do."),
        None => format!("You see this machine as \"{now}\" again, as others do."),
    })
}

/// Finds a machine by its fingerprint, by what our owner calls it or, if there is
/// no such machine, by what one calls itself.
fn find(text: &str, known: &[Known]) -> Result<NodeId> {
    // The fingerprint is the first because nobody can choose it, so nobody can
    // take the one of another. Nicknames come before the names that they replace,
    // so that one is enough to tell apart two machines with the same name.
    let ways: [fn(&Known) -> String; 3] = [
        |machine| fingerprint(machine.id),
        |machine| machine.name.clone(),
        |machine| machine.own_name.clone(),
    ];
    let called_so = |name_of: fn(&Known) -> String| {
        let is_meant = |machine: &&Known| name_of(machine).eq_ignore_ascii_case(text);
        known.iter().filter(is_meant).map(|machine| machine.id).collect::<Vec<_>>()
    };
    let found = ways.into_iter().map(called_so).find(|found| !found.is_empty());
    match found.as_deref() {
        Some([id]) => Ok(*id),
        Some(several) => {
            let fingerprints: Vec<String> = several.iter().copied().map(fingerprint).collect();
            bail!(
                "{} machines are called \"{text}\": write the fingerprint of the one that you \
                 mean, {}, or give one of them a nickname with \"mulo nickname\"",
                several.len(),
                fingerprints.join(" or ")
            )
        }
        None => {
            let names: Vec<&str> = known.iter().map(|machine| machine.name.as_str()).collect();
            bail!("you trust no machine called \"{text}\": you can choose {}", names.join(" or "))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::round::tests::someone;

    /// Machines number 1, 2 and so on, with what our owner calls them and what
    /// they call themselves.
    fn machines(names: &[(&str, &str)]) -> Vec<Known> {
        let machine = |(number, (name, own_name)): (u8, &(&str, &str))| Known {
            id: someone(number),
            name: name.to_string(),
            own_name: own_name.to_string(),
        };
        (1..).zip(names).map(machine).collect()
    }

    #[test]
    fn a_machine_is_found_by_its_name_or_by_its_fingerprint() {
        let known = machines(&[("laptop", "laptop"), ("Work PC", "Work PC")]);
        for text in ["Work PC", "work pc", &fingerprint(someone(2))] {
            assert_eq!(find(text, &known).unwrap(), someone(2));
        }
        let error = find("tablet", &known).unwrap_err().to_string();
        let advice = "no machine called \"tablet\": you can choose laptop or Work PC";
        assert!(error.contains(advice), "{error}");
    }

    #[test]
    fn machines_with_the_same_name_are_told_apart_by_their_fingerprints() {
        let known = machines(&[("laptop", "laptop"), ("pc", "pc"), ("pc", "pc")]);
        let error = find("pc", &known).unwrap_err().to_string();
        let [two, three] = [2, 3].map(|number| fingerprint(someone(number)));
        assert!(error.contains(&format!("you mean, {two} or {three}")), "{error}");
        assert_eq!(find(&three, &known).unwrap(), someone(3));
    }

    #[test]
    fn one_nickname_is_enough_to_tell_two_machines_apart() {
        let known = machines(&[("attic", "pc"), ("pc", "pc"), ("tablet", "old tablet")]);
        assert_eq!(find("attic", &known).unwrap(), someone(1));
        assert_eq!(find("pc", &known).unwrap(), someone(2));
        assert_eq!(find("old tablet", &known).unwrap(), someone(3), "nobody else is called so");
    }

    #[test]
    fn a_name_that_looks_like_the_fingerprint_of_another_machine_deceives_nobody() {
        let code = fingerprint(someone(1));
        let known = machines(&[("pc", "pc"), (&code, &code)]);
        assert_eq!(find(&code, &known).unwrap(), someone(1));
    }
}
