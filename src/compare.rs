//! Decides whether two machines that ran the same unit got the same result.
//!
//! Machines of the same kind must agree exactly. Different kinds round numbers
//! in different ways, so their results are compared as numbers, within a
//! tolerance chosen by the author of the job.

use std::collections::BTreeMap;
use std::io::Cursor;
use std::path::Path;

use anyhow::Result;
use png::Transformations;
use safetensors::{Dtype, SafeTensors};
use serde_json::Value;

use crate::job::UnitFile;
use crate::results::split_npy;
use crate::store::Store;

/// Smaller numbers are taken for zero. What machines leave there is noise.
const NEARLY_ZERO: f64 = 1e-6;
/// A small PNG file can grow a thousand times when it is opened.
const LARGEST_PICTURE: usize = 1 << 28;

/// Whether two units left the same results. Without a tolerance they must be
/// identical.
pub fn agree(
    one: &[UnitFile],
    other: &[UnitFile],
    tolerance: Option<f64>,
    store: &Store,
) -> Result<bool> {
    let other: BTreeMap<&str, &UnitFile> =
        other.iter().map(|file| (file.path.as_str(), file)).collect();
    if one.len() != other.len() {
        return Ok(false);
    }
    for file in one {
        let Some(twin) = other.get(file.path.as_str()) else { return Ok(false) };
        if file.hash == twin.hash {
            continue;
        }
        let Some(tolerance) = tolerance else { return Ok(false) };
        let (content, twin) = (store.read(file.hash)?, store.read(twin.hash)?);
        // A file that cannot be read is not like any other.
        if !are_close(&file.path, &content, &twin, tolerance).unwrap_or(false) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Compares two files of the same format. Returns nothing if one is damaged.
fn are_close(path: &str, one: &[u8], other: &[u8], tolerance: f64) -> Option<bool> {
    match Path::new(path).extension()?.to_str()? {
        "safetensors" => safetensors_are_close(one, other, tolerance),
        "npy" => npy_are_close(one, other, tolerance),
        "png" => png_are_close(one, other, tolerance),
        "csv" => csv_are_close(one, other, tolerance),
        "json" => {
            let read = |file| serde_json::from_slice(file).ok();
            Some(json_are_close(&read(one)?, &read(other)?, tolerance))
        }
        _ => None,
    }
}

/// Whether two lists of numbers are near each other, compared to their size.
/// With a tolerance of 0.01, one can be 1% away from the other.
fn are_near(
    one: impl Iterator<Item = f64>,
    other: impl Iterator<Item = f64>,
    tolerance: f64,
) -> bool {
    let (mut distance, mut size) = (0.0, 0.0);
    for (a, b) in one.zip(other) {
        // Infinities, and results that are not numbers, are right if both
        // machines got them.
        if a.is_nan() && b.is_nan() || a.is_infinite() && a == b {
            continue;
        }
        distance += (a - b).powi(2);
        size += a.powi(2).max(b.powi(2));
    }
    // A single infinity must not make everything else look near.
    distance.is_finite() && distance.sqrt() <= tolerance * size.sqrt().max(NEARLY_ZERO)
}

fn safetensors_are_close(one: &[u8], other: &[u8], tolerance: f64) -> Option<bool> {
    let (one, other) = (SafeTensors::deserialize(one).ok()?, SafeTensors::deserialize(other).ok()?);
    if one.len() != other.len() {
        return Some(false);
    }
    for (name, tensor) in one.iter() {
        let twin = other.tensor(name).ok()?;
        let dtype = tensor.dtype();
        let is_close = twin.dtype() == dtype
            && twin.shape() == tensor.shape()
            && are_near(numbers(dtype, tensor.data())?, numbers(dtype, twin.data())?, tolerance);
        if !is_close {
            return Some(false);
        }
    }
    Some(true)
}

fn npy_are_close(one: &[u8], other: &[u8], tolerance: f64) -> Option<bool> {
    let ((description, one), (other_description, other)) = (split_npy(one)?, split_npy(other)?);
    if description != other_description || one.len() != other.len() {
        return Some(false);
    }
    let (_, dtype) = description.split_once("'descr': '")?;
    let dtype = match dtype.split('\'').next()? {
        "<f8" => Dtype::F64,
        "<f4" => Dtype::F32,
        "<f2" => Dtype::F16,
        "<i8" => Dtype::I64,
        "<i4" => Dtype::I32,
        "<i2" => Dtype::I16,
        "|i1" => Dtype::I8,
        "<u8" => Dtype::U64,
        "<u4" => Dtype::U32,
        "<u2" => Dtype::U16,
        "|u1" => Dtype::U8,
        "|b1" => Dtype::BOOL,
        _ => return None,
    };
    Some(are_near(numbers(dtype, one)?, numbers(dtype, other)?, tolerance))
}

/// Reads numbers of any type one after the other.
fn numbers(dtype: Dtype, bytes: &[u8]) -> Option<Box<dyn Iterator<Item = f64> + '_>> {
    fn read<const SIZE: usize>(
        bytes: &[u8],
        convert: fn([u8; SIZE]) -> f64,
    ) -> Option<Box<dyn Iterator<Item = f64> + '_>> {
        Some(Box::new(bytes.as_chunks().0.iter().map(move |number| convert(*number))))
    }
    match dtype {
        Dtype::F64 => read(bytes, f64::from_le_bytes),
        Dtype::F32 => read(bytes, |number| f32::from_le_bytes(number).into()),
        Dtype::F16 => read(bytes, |number| from_half(u16::from_le_bytes(number))),
        // A 32-bit number without its last 16 bits.
        Dtype::BF16 => read(bytes, |[low, high]| f32::from_le_bytes([0, 0, low, high]).into()),
        Dtype::I64 => read(bytes, |number| i64::from_le_bytes(number) as f64),
        Dtype::I32 => read(bytes, |number| i32::from_le_bytes(number).into()),
        Dtype::I16 => read(bytes, |number| i16::from_le_bytes(number).into()),
        Dtype::I8 => read(bytes, |number| i8::from_le_bytes(number).into()),
        Dtype::U64 => read(bytes, |number| u64::from_le_bytes(number) as f64),
        Dtype::U32 => read(bytes, |number| u32::from_le_bytes(number).into()),
        Dtype::U16 => read(bytes, |number| u16::from_le_bytes(number).into()),
        Dtype::U8 | Dtype::BOOL => read(bytes, |[number]| number.into()),
        _ => None,
    }
}

/// Reads a 16-bit number: a sign, 5 bits of exponent and 10 of fraction.
fn from_half(bits: u16) -> f64 {
    let sign = if bits >> 15 == 0 { 1.0 } else { -1.0 };
    let exponent = i32::from(bits >> 10 & 0x1f);
    let fraction = f64::from(bits & 0x3ff) / 1024.0;
    sign * match exponent {
        0 => fraction * 2f64.powi(-14),
        0x1f if fraction == 0.0 => f64::INFINITY,
        0x1f => f64::NAN,
        _ => (1.0 + fraction) * 2f64.powi(exponent - 15),
    }
}

fn png_are_close(one: &[u8], other: &[u8], tolerance: f64) -> Option<bool> {
    let ((one_size, one), (other_size, other)) = (open_png(one)?, open_png(other)?);
    let pixels = |picture: Vec<u8>| picture.into_iter().map(f64::from);
    Some(one_size == other_size && are_near(pixels(one), pixels(other), tolerance))
}

/// Returns the size of a picture and its colours, as numbers up to 255.
fn open_png(file: &[u8]) -> Option<((u32, u32, usize), Vec<u8>)> {
    let mut decoder = png::Decoder::new(Cursor::new(file));
    decoder.set_transformations(Transformations::EXPAND | Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let size = reader.output_buffer_size().filter(|size| *size <= LARGEST_PICTURE)?;
    let mut colours = vec![0; size];
    let frame = reader.next_frame(&mut colours).ok()?;
    Some(((frame.width, frame.height, frame.color_type.samples()), colours))
}

fn json_are_close(one: &Value, other: &Value, tolerance: f64) -> bool {
    match (one, other) {
        (Value::Number(a), Value::Number(b)) => {
            are_near(a.as_f64().into_iter(), b.as_f64().into_iter(), tolerance)
        }
        (Value::Array(a), Value::Array(b)) => {
            let numbers =
                |list: &[Value]| list.iter().map(Value::as_f64).collect::<Option<Vec<_>>>();
            a.len() == b.len()
                && match (numbers(a), numbers(b)) {
                    (Some(a), Some(b)) => are_near(a.into_iter(), b.into_iter(), tolerance),
                    _ => a.iter().zip(b).all(|(a, b)| json_are_close(a, b, tolerance)),
                }
        }
        (Value::Object(a), Value::Object(b)) => {
            let is_close = |(name, a)| b.get(name).is_some_and(|b| json_are_close(a, b, tolerance));
            a.len() == b.len() && a.iter().all(is_close)
        }
        _ => one == other,
    }
}

fn csv_are_close(one: &[u8], other: &[u8], tolerance: f64) -> Option<bool> {
    let cells = |file| Some(std::str::from_utf8(file).ok()?.split([',', '\n']).map(str::trim));
    let (one, other) = (cells(one)?, cells(other)?);
    if one.clone().count() != other.clone().count() {
        return Some(false);
    }
    let is_close = |(a, b): (&str, &str)| match (a.parse(), b.parse()) {
        (Ok(a), Ok(b)) => are_near([a].into_iter(), [b].into_iter(), tolerance),
        _ => a == b,
    };
    Some(one.zip(other).all(is_close))
}

#[cfg(test)]
mod tests {
    use super::*;
    use safetensors::tensor::TensorView;

    /// Whether these pass for the same result, with a tolerance of 1%.
    fn close(path: &str, one: &[u8], other: &[u8]) -> bool {
        are_close(path, one, other, 0.01).unwrap_or(false)
    }

    fn tensor(dtype: Dtype, bytes: &[u8]) -> Vec<u8> {
        let shape = vec![bytes.len() * 8 / dtype.bitsize()];
        let view = TensorView::new(dtype, shape, bytes).unwrap();
        safetensors::serialize([("weights", view)], None).unwrap()
    }

    fn floats(numbers: &[f32]) -> Vec<u8> {
        let bytes: Vec<u8> = numbers.iter().flat_map(|number| number.to_le_bytes()).collect();
        tensor(Dtype::F32, &bytes)
    }

    fn npy(description: &str, bytes: &[u8]) -> Vec<u8> {
        let mut file = b"\x93NUMPY\x01\x00".to_vec();
        file.extend((description.len() as u16).to_le_bytes());
        file.extend(description.as_bytes());
        file.extend(bytes);
        file
    }

    fn picture(width: u32, colours: &[u8]) -> Vec<u8> {
        let mut file = Vec::new();
        let mut encoder = png::Encoder::new(&mut file, width, colours.len() as u32 / width);
        encoder.set_color(png::ColorType::Grayscale);
        encoder.write_header().unwrap().write_image_data(colours).unwrap();
        file
    }

    #[test]
    fn tensors_are_compared_by_value() {
        let close = |one: &[u8], other: &[u8]| close("a.safetensors", one, other);
        assert!(close(&floats(&[1.0, 2.0]), &floats(&[1.0001, 2.0])));
        assert!(!close(&floats(&[1.0, 2.0]), &floats(&[1.1, 2.0])));
        assert!(!close(&floats(&[1.0, 2.0]), &floats(&[1.0])));
        assert!(!close(&floats(&[1.0]), b"garbage"));
    }

    #[test]
    fn a_result_that_is_not_a_number_is_only_right_if_both_have_it() {
        let close =
            |one: &[f32], other: &[f32]| close("a.safetensors", &floats(one), &floats(other));
        assert!(close(&[1.0, f32::NAN, f32::INFINITY], &[1.0, -f32::NAN, f32::INFINITY]));
        assert!(!close(&[1.0, 2.0], &[1.0, f32::NAN]));
        assert!(!close(&[1.0, f32::INFINITY], &[1.0, 2.0]));
        assert!(!close(&[1.0, f32::INFINITY], &[9.0, f32::INFINITY]));
    }

    #[test]
    fn noise_around_zero_is_not_a_difference() {
        assert!(close("a.json", br#"{"bias": 0.0}"#, br#"{"bias": -1.2e-17}"#));
        assert!(!close("a.json", br#"{"bias": 0.0}"#, br#"{"bias": 0.1}"#));
    }

    #[test]
    fn numbers_of_16_bits_are_understood() {
        // 1.0, -2.0, the smallest number, infinity
        let half = [0x3c00_u16, 0xc000, 0x0001, 0x7c00].map(from_half);
        assert_eq!(half, [1.0, -2.0, 2f64.powi(-24), f64::INFINITY]);
        let numbers: Vec<f64> = numbers(Dtype::BF16, &[0x80, 0x3f]).unwrap().collect();
        assert_eq!(numbers, [1.0]);
    }

    #[test]
    fn arrays_are_compared_by_value_unless_they_hold_something_else() {
        let floats = "{'descr': '<f4', 'fortran_order': False, 'shape': (1,), }";
        let one = npy(floats, &1.0_f32.to_le_bytes());
        assert!(close("a.npy", &one, &npy(floats, &1.0001_f32.to_le_bytes())));
        assert!(!close("a.npy", &one, &npy(floats, &1.1_f32.to_le_bytes())));
        assert!(!close("a.npy", &one, &one[..20]));
        // Python objects are never read, because they can carry code.
        let objects = npy("{'descr': '|O', 'shape': (1,), }", b"code");
        assert!(!close("a.npy", &objects, &objects));
    }

    #[test]
    fn text_must_be_the_same_and_numbers_close() {
        let one = br#"{"name": "a", "scores": [0.5, 1e-9], "best": {"loss": 2}}"#;
        assert!(close(
            "a.json",
            one,
            br#"{"best": {"loss": 2.001}, "scores": [0.5, 0], "name": "a"}"#
        ));
        assert!(!close(
            "a.json",
            one,
            br#"{"name": "b", "scores": [0.5, 1e-9], "best": {"loss": 2}}"#
        ));
        assert!(!close("a.json", one, br#"{"name": "a", "scores": [0.5], "best": {"loss": 2}}"#));

        assert!(close("a.csv", b"name,score\na,0.5\n", b"name,score\r\na,0.5001\r\n"));
        assert!(!close("a.csv", b"name,score\na,0.5\n", b"name,score\na,0.6\n"));
        assert!(!close("a.csv", b"name,score\na,0.5\n", b"name,score\nb,0.5\n"));
    }

    #[test]
    fn pictures_are_compared_by_colour() {
        let one = picture(2, &[200, 100, 0, 50]);
        assert!(close("a.png", &one, &picture(2, &[201, 100, 0, 50])));
        assert!(!close("a.png", &one, &picture(2, &[0, 100, 200, 50])));
        assert!(!close("a.png", &one, &picture(4, &[200, 100, 0, 50])));
    }

    #[test]
    fn machines_of_the_same_kind_must_agree_exactly() {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::open(folder.path().into(), crate::quantity::Size::gigabytes(1)).unwrap();
        let result = |path: &str, content: &[u8]| {
            let (hash, size) = store.add(content).unwrap();
            vec![UnitFile { path: path.into(), hash, size }]
        };
        let one = result("a.json", b"1.0");
        assert!(agree(&one, &result("a.json", b"1.0"), None, &store).unwrap());
        assert!(!agree(&one, &result("a.json", b"1.0001"), None, &store).unwrap());
        assert!(agree(&one, &result("a.json", b"1.0001"), Some(0.01), &store).unwrap());
        assert!(!agree(&one, &result("b.json", b"1.0"), Some(0.01), &store).unwrap());
        assert!(!agree(&one, &[], Some(0.01), &store).unwrap());
    }
}
