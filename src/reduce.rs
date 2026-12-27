//! Averages the states that the units of a round arrived at.
//!
//! Averaging works because all units of a round start from the same state and
//! then learn from different data. States are files in the safetensors format.
//! They come from other machines, so those that cannot be averaged have to be
//! found first.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use safetensors::{Dtype, SafeTensors, tensor::TensorView};

use crate::net::NodeId;
use crate::text::printable;

/// The names, types and shapes of the tensors in a state, such as
/// `"output.weight" F32 [10, 512]`. States can be averaged if these are the same.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Outline(Arc<BTreeSet<String>>);

impl Outline {
    /// Fails if nothing could be averaged with this state.
    pub fn of(state: &[u8]) -> Result<Outline> {
        let describe = |(name, tensor): (&str, TensorView)| {
            format!("{name:?} {:?} {:?}", tensor.dtype(), tensor.shape())
        };
        Ok(Outline(Arc::new(open(state)?.iter().map(describe).collect())))
    }

    /// Says what is here and not in the other one, or the other way round.
    fn difference(&self, other: &Outline) -> String {
        let more = self.0.difference(&other.0).next().map(|tensor| format!("has {tensor}"));
        let less = other.0.difference(&self.0).next().map(|tensor| format!("has no {tensor}"));
        printable(&more.or(less).unwrap_or_default())
    }
}

/// Finds the units whose state cannot be averaged with the others, and says why.
/// Each state comes with the machine that has made it.
///
/// The right ones are like those that we have made or, if there are none, like
/// most of them. If nobody can say which are right, all are wrong.
pub fn find_misfits(states: &[(NodeId, Outline)], us: NodeId) -> Vec<(u32, String)> {
    let has_ours = states.iter().any(|(worker, _)| *worker == us);
    let mut votes: HashMap<&Outline, usize> = HashMap::new();
    for (_, outline) in states.iter().filter(|(worker, _)| *worker == us || !has_ours) {
        *votes.entry(outline).or_default() += 1;
    }
    let most = votes.values().copied().max().unwrap_or_default();
    let mut winners = votes.into_iter().filter(|(_, votes)| *votes == most);
    let right = winners.next().filter(|_| winners.next().is_none()).map(|(outline, _)| outline);

    let mut misfits = Vec::new();
    for (unit, (_, outline)) in (0..).zip(states) {
        if right == Some(outline) {
            continue;
        }
        let is_better = |other: &Outline| right.map_or(other != outline, |right| other == right);
        if let Some(better) = states.iter().position(|(_, other)| is_better(other)) {
            let difference = outline.difference(&states[better].1);
            misfits.push((unit, format!("its state {difference}, unlike that of unit {better}")));
        }
    }
    misfits
}

/// Averages states that have the same outline.
pub fn average(states: &[Vec<u8>]) -> Result<Vec<u8>> {
    let states = states.iter().map(|state| open(state)).collect::<Result<Vec<_>>>()?;
    let first = states.first().context("there are no states to average")?;

    let mut averages = Vec::new();
    for (name, model) in first.iter() {
        let mut tensors = Vec::new();
        for state in &states {
            let tensor = state.tensor(name)?;
            let is_alike = tensor.dtype() == model.dtype() && tensor.shape() == model.shape();
            ensure!(is_alike, "\"{name}\" is not the same tensor in all states");
            tensors.push(tensor.data());
        }
        let average = match model.dtype() {
            // A complex number is two others, one after the other.
            Dtype::F32 | Dtype::C64 => average_f32(&tensors),
            Dtype::F64 => average_f64(&tensors),
            // Counters and other whole numbers have no meaningful average.
            _ => tensors[0].to_vec(),
        };
        averages.push((name, model.dtype(), model.shape().to_vec(), average));
    }

    let views = averages
        .iter()
        .map(|(name, dtype, shape, data)| Ok((name, TensorView::new(*dtype, shape.clone(), data)?)))
        .collect::<Result<Vec<_>>>()?;
    Ok(safetensors::serialize(views, None)?)
}

/// Opens a state that has to be averaged.
fn open(state: &[u8]) -> Result<SafeTensors<'_>> {
    let state = SafeTensors::deserialize(state).context("it is not in the safetensors format")?;
    for (name, tensor) in state.iter() {
        ensure!(
            is_precise(tensor.dtype()),
            "\"{name}\" uses numbers of less than 32 bits: save the state with 32-bit ones to \
             average it"
        );
    }
    Ok(state)
}

/// Whether the average of such numbers is another one like them. Whole numbers are
/// not averaged, so they may have as few bits as they like.
fn is_precise(dtype: Dtype) -> bool {
    let is_whole = matches!(dtype, Dtype::BOOL | Dtype::U8 | Dtype::I8 | Dtype::U16 | Dtype::I16);
    is_whole || dtype.bitsize() >= 32
}

fn average_f32(tensors: &[&[u8]]) -> Vec<u8> {
    let mut sums = vec![0.0; tensors[0].len() / 4];
    for tensor in tensors {
        for (sum, bytes) in sums.iter_mut().zip(tensor.as_chunks::<4>().0) {
            *sum += f64::from(f32::from_le_bytes(*bytes));
        }
    }
    let count = tensors.len() as f64;
    sums.iter().flat_map(|sum| ((sum / count) as f32).to_le_bytes()).collect()
}

fn average_f64(tensors: &[&[u8]]) -> Vec<u8> {
    let mut sums = vec![0.0; tensors[0].len() / 8];
    for tensor in tensors {
        for (sum, bytes) in sums.iter_mut().zip(tensor.as_chunks::<8>().0) {
            *sum += f64::from_le_bytes(*bytes);
        }
    }
    let count = tensors.len() as f64;
    sums.iter().flat_map(|sum| (sum / count).to_le_bytes()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::round::tests::someone;

    fn state(name: &str, dtype: Dtype, bytes: Vec<u8>, shape: usize) -> Vec<u8> {
        let tensor = TensorView::new(dtype, vec![shape], &bytes).unwrap();
        safetensors::serialize([(name, tensor)], None).unwrap()
    }

    fn weights(numbers: &[f32]) -> Vec<u8> {
        let bytes = numbers.iter().flat_map(|number| number.to_le_bytes()).collect();
        state("weights", Dtype::F32, bytes, numbers.len())
    }

    #[test]
    fn weights_are_averaged() {
        let average = average(&[weights(&[1.0, 2.0]), weights(&[3.0, 6.0])]).unwrap();
        assert_eq!(average, weights(&[2.0, 4.0]));
    }

    #[test]
    fn states_of_different_networks_have_no_average() {
        let (one, other) = (weights(&[1.0]), state("biases", Dtype::F32, vec![0; 4], 1));
        assert!(average(&[one.clone(), other]).is_err());
        assert!(average(&[one, weights(&[1.0, 2.0])]).is_err());
    }

    #[test]
    fn whole_numbers_are_taken_from_the_first_state() {
        let steps = |count: i64| state("step", Dtype::I64, count.to_le_bytes().to_vec(), 1);
        assert_eq!(average(&[steps(7), steps(9)]).unwrap(), steps(7));
    }

    #[test]
    fn complex_numbers_are_averaged_too() {
        let number = |real: f32, imaginary: f32| {
            let bytes = [real.to_le_bytes(), imaginary.to_le_bytes()].concat();
            state("filter", Dtype::C64, bytes, 1)
        };
        assert_eq!(average(&[number(1.0, 4.0), number(3.0, 8.0)]).unwrap(), number(2.0, 6.0));
    }

    #[test]
    fn a_state_that_nothing_could_be_averaged_with_is_refused() {
        let refuse = |state: &[u8]| format!("{:#}", Outline::of(state).unwrap_err());
        assert!(refuse(b"not a state").contains("not in the safetensors format"));
        for (dtype, size) in [(Dtype::F16, 2), (Dtype::BF16, 2), (Dtype::F8_E4M3, 1)] {
            let reason = refuse(&state("weights", dtype, vec![0; size], 1));
            assert!(reason.contains("save the state with 32-bit ones"), "{reason}");
        }
        assert!(Outline::of(&state("mask", Dtype::BOOL, vec![1], 1)).is_ok());
    }

    /// The misfits among the states of units that these machines did.
    fn misfits(states: &[(u8, Vec<u8>)]) -> Vec<(u32, String)> {
        let outline =
            |(worker, state): &(u8, Vec<u8>)| (someone(*worker), Outline::of(state).unwrap());
        let us = someone(0);
        find_misfits(&states.iter().map(outline).collect::<Vec<_>>(), us)
    }

    #[test]
    fn a_state_unlike_most_others_does_not_fit() {
        let (good, other) = (weights(&[1.0, 2.0]), weights(&[1.0]));
        assert!(misfits(&[]).is_empty());
        assert!(misfits(&[(1, good.clone()), (2, weights(&[5.0, 6.0]))]).is_empty());
        assert_eq!(
            misfits(&[(1, other), (2, good.clone()), (3, good)]),
            [(0, "its state has \"weights\" F32 [1], unlike that of unit 1".to_owned())]
        );
    }

    #[test]
    fn our_own_state_counts_more_than_those_of_all_others() {
        let (ours, other) = (weights(&[1.0]), state("biases", Dtype::F32, vec![0; 4], 1));
        let misfits = misfits(&[(1, other.clone()), (0, ours), (2, other)]);
        assert_eq!(misfits.iter().map(|(unit, _)| *unit).collect::<Vec<_>>(), [0, 2]);
    }

    #[test]
    fn if_nobody_can_say_which_states_are_right_all_are_wrong() {
        let (one, other) = (weights(&[1.0]), weights(&[1.0, 2.0]));
        for (first, second) in [(1, 2), (0, 0)] {
            assert_eq!(misfits(&[(first, one.clone()), (second, other.clone())]).len(), 2);
        }
    }
}
