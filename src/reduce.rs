//! Averages the states that the units of a round arrived at.
//!
//! Averaging works because all units of a round start from the same state and
//! then learn from different data.

use anyhow::{Context, Result, bail, ensure};
use safetensors::{Dtype, SafeTensors, tensor::TensorView};

/// Averages files in the safetensors format, which must hold the same tensors.
pub fn average(states: &[Vec<u8>]) -> Result<Vec<u8>> {
    let states: Vec<SafeTensors> = states
        .iter()
        .map(|state| SafeTensors::deserialize(state))
        .collect::<Result<_, _>>()
        .context("a state is not in the safetensors format")?;
    let first = states.first().context("there are no states to average")?;

    let mut averages = Vec::new();
    for (name, model) in first.iter() {
        let mut tensors = Vec::new();
        for state in &states {
            let tensor =
                state.tensor(name).with_context(|| format!("a state has no \"{name}\""))?;
            ensure!(
                tensor.dtype() == model.dtype() && tensor.shape() == model.shape(),
                "\"{name}\" has a different shape or type in some states"
            );
            tensors.push(tensor.data());
        }
        let average = match model.dtype() {
            Dtype::F32 => average_f32(&tensors),
            Dtype::F64 => average_f64(&tensors),
            Dtype::F16 | Dtype::BF16 => {
                bail!(
                    "\"{name}\" uses 16-bit numbers: save the state with 32-bit ones to average it"
                )
            }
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
    fn whole_numbers_are_taken_from_the_first_state() {
        let steps = |count: i64| state("step", Dtype::I64, count.to_le_bytes().to_vec(), 1);
        assert_eq!(average(&[steps(7), steps(9)]).unwrap(), steps(7));
    }

    #[test]
    fn states_of_different_networks_are_refused() {
        assert!(average(&[weights(&[1.0]), weights(&[1.0, 2.0])]).is_err());
        let other = state("biases", Dtype::F32, vec![0; 4], 1);
        assert!(average(&[weights(&[1.0]), other]).is_err());
        assert!(average(&[b"not a state".to_vec()]).is_err());
    }
}
