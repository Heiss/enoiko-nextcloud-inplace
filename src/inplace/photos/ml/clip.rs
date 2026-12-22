//! CLIP: photos and sentences as vectors in one space, so that a sentence
//! finds the photos it describes.

use std::path::Path;

use image::RgbImage;
use image::imageops::{self, FilterType};

use super::catalog::{ClipSet, TextEncoder};
use super::engine::Model;
use super::tokenizer::Tokenizer;
use crate::infrastructure::services::face_geometry::l2_normalize;

const SIDE: u32 = 224;
const MEAN: [f32; 3] = [0.481_454_66, 0.457_827_5, 0.408_210_73];
const STD: [f32; 3] = [0.268_629_54, 0.261_302_6, 0.275_777_1];

pub struct ImageEncoder {
    model: Model,
    dim: usize,
}

impl ImageEncoder {
    pub fn load(dir: &Path, set: &ClipSet) -> Result<Self, String> {
        Ok(Self {
            model: Model::image(&dir.join(set.image.name), SIDE as usize, SIDE as usize)?,
            dim: set.dim,
        })
    }

    pub fn embed(&self, img: &RgbImage) -> Result<Vec<f32>, String> {
        let side = SIDE as usize;
        let out = self.model.run_image(side, side, preprocess(img))?;
        unit(out, self.dim)
    }
}

pub struct SentenceEncoder {
    model: Model,
    tokenizer: Tokenizer,
    /// Row-major `dim × hidden` matrix applied to the mean of the token
    /// vectors; none when the model already answers with the sentence.
    projection: Option<Vec<f32>>,
    len: usize,
    dim: usize,
}

impl SentenceEncoder {
    pub fn load(dir: &Path, set: &ClipSet) -> Result<Self, String> {
        let read = |name: &str| {
            let path = dir.join(name);
            std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))
        };
        let (len, projection) = match &set.encoder {
            TextEncoder::Clip => (77, None),
            TextEncoder::MeanAndProjection { projection } => (
                48,
                Some(read_matrix(&read(projection.name)?, "linear.weight")?),
            ),
        };
        Ok(Self {
            model: Model::text(&dir.join(set.text.name), len)?,
            tokenizer: Tokenizer::from_file(&read(set.tokenizer.name)?)?,
            projection,
            len,
            dim: set.dim,
        })
    }

    pub fn embed(&self, sentence: &str) -> Result<Vec<f32>, String> {
        let t = self.tokenizer.encode(sentence, self.len);
        let mut out = self.model.run_text(&t.ids, &t.mask)?;
        if let Some(matrix) = &self.projection {
            let tokens = out.first().ok_or("the text encoder answered nothing")?;
            out = vec![project(&mean(tokens, &t.mask)?, matrix, self.dim)?];
        }
        unit(out, self.dim)
    }
}

/// The first output as a unit vector of the promised length.
fn unit(out: Vec<Vec<f32>>, dim: usize) -> Result<Vec<f32>, String> {
    let mut v = out.into_iter().next().ok_or("the model answered nothing")?;
    if v.len() != dim {
        return Err(format!(
            "expected {dim} numbers, the model gave {}",
            v.len()
        ));
    }
    l2_normalize(&mut v);
    Ok(v)
}

/// Mean over the tokens the mask keeps.
fn mean(tokens: &[f32], mask: &[i64]) -> Result<Vec<f32>, String> {
    if mask.is_empty() || !tokens.len().is_multiple_of(mask.len()) {
        return Err("token vectors do not match the mask".into());
    }
    let hidden = tokens.len() / mask.len();
    let mut sum = vec![0.0; hidden];
    let mut n = 0.0;
    for (vector, _) in tokens
        .chunks_exact(hidden)
        .zip(mask)
        .filter(|(_, m)| **m != 0)
    {
        sum.iter_mut().zip(vector).for_each(|(s, v)| *s += v);
        n += 1.0;
    }
    if n > 0.0 {
        sum.iter_mut().for_each(|s| *s /= n);
    }
    Ok(sum)
}

fn project(v: &[f32], matrix: &[f32], dim: usize) -> Result<Vec<f32>, String> {
    if matrix.len() != dim * v.len() {
        return Err("the projection does not fit the text encoder".into());
    }
    Ok(matrix
        .chunks_exact(v.len())
        .map(|row| row.iter().zip(v).map(|(a, b)| a * b).sum())
        .collect())
}

/// One `F32` tensor of a safetensors file: an 8-byte little-endian header
/// length, a JSON header, the data.
fn read_matrix(file: &[u8], name: &str) -> Result<Vec<f32>, String> {
    let bad = || format!("no usable tensor {name} in the safetensors file");
    let (len, rest) = file.split_first_chunk::<8>().ok_or_else(bad)?;
    let len = usize::try_from(u64::from_le_bytes(*len)).map_err(|_| bad())?;
    let header: serde_json::Value =
        serde_json::from_slice(rest.get(..len).ok_or_else(bad)?).map_err(|_| bad())?;
    let entry = &header[name];
    let at = |i: usize| {
        entry["data_offsets"][i]
            .as_u64()
            .and_then(|v| usize::try_from(v).ok())
    };
    if entry["dtype"] != "F32" {
        return Err(bad());
    }
    let data = rest
        .get(len..)
        .and_then(|d| d.get(at(0)?..at(1)?))
        .ok_or_else(bad)?;
    Ok(data
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect())
}

/// CLIP's input: the shorter side to 224 (bicubic), the centre square,
/// normalised per channel.
fn preprocess(img: &RgbImage) -> Vec<f32> {
    let (w, h) = img.dimensions();
    let scale = f64::from(SIDE) / f64::from(w.min(h).max(1));
    let fit = |v: u32| ((f64::from(v) * scale).round() as u32).max(SIDE);
    let small = imageops::resize(img, fit(w), fit(h), FilterType::CatmullRom);
    let (x, y) = ((small.width() - SIDE) / 2, (small.height() - SIDE) / 2);
    let crop = imageops::crop_imm(&small, x, y, SIDE, SIDE).to_image();
    let plane = (SIDE * SIDE) as usize;
    let mut out = vec![0.0; 3 * plane];
    for (i, px) in crop.pixels().enumerate() {
        for c in 0..3 {
            out[c * plane + i] = (f32::from(px[c]) / 255.0 - MEAN[c]) / STD[c];
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preprocess_crops_the_centre_and_normalises() {
        // White centre square, black sides: only the centre must remain.
        let img = RgbImage::from_fn(600, 200, |x, _| {
            image::Rgb([if (200..400).contains(&x) { 255 } else { 0 }; 3])
        });
        let t = preprocess(&img);
        assert_eq!(t.len(), 3 * 224 * 224);
        let mid = 112 * 224 + 112;
        assert!((t[mid] - (1.0 - MEAN[0]) / STD[0]).abs() < 1e-4);
        let blue = t[2 * 224 * 224 + mid];
        assert!((blue - (1.0 - MEAN[2]) / STD[2]).abs() < 1e-4);
    }

    #[test]
    fn a_tiny_or_extreme_image_still_fills_the_square() {
        for (w, h) in [(1, 1), (1, 900), (900, 1), (223, 224)] {
            assert_eq!(preprocess(&RgbImage::new(w, h)).len(), 3 * 224 * 224);
        }
    }

    #[test]
    fn padding_does_not_count_in_the_mean() {
        let tokens = [1.0, 2.0, 3.0, 4.0, 100.0, 100.0];
        assert_eq!(mean(&tokens, &[1, 1, 0]).unwrap(), [2.0, 3.0]);
        assert!(mean(&tokens, &[1, 1, 1, 1]).is_err());
    }

    #[test]
    fn projection_is_row_major() {
        let v = project(&[1.0, 2.0], &[1.0, 0.0, 0.0, 1.0, 1.0, 1.0], 3).unwrap();
        assert_eq!(v, [1.0, 2.0, 3.0]);
        assert!(project(&[1.0], &[1.0, 2.0], 3).is_err());
    }

    #[test]
    fn a_matrix_is_read_from_safetensors_and_junk_is_refused() {
        let header = br#"{"linear.weight":{"dtype":"F32","shape":[1,2],"data_offsets":[0,8]}}"#;
        let mut file = (header.len() as u64).to_le_bytes().to_vec();
        file.extend_from_slice(header);
        file.extend_from_slice(&1.5f32.to_le_bytes());
        file.extend_from_slice(&(-2.0f32).to_le_bytes());
        assert_eq!(read_matrix(&file, "linear.weight").unwrap(), [1.5, -2.0]);
        assert!(read_matrix(&file, "other").is_err());
        assert!(read_matrix(&file[..file.len() - 4], "linear.weight").is_err());
        assert!(read_matrix(&u64::MAX.to_le_bytes(), "x").is_err());
    }
}
