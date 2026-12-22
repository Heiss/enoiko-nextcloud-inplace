//! Faces: find them, turn each upright, describe it as a vector.
//!
//! Two pairs of models are supported: `YuNet` + `SFace` (OpenCV's, free for
//! any use) and `SCRFD` + `ArcFace` (InsightFace's, more accurate, weights for
//! non-commercial use only). The geometry both share is upstream's
//! [`face_geometry`](crate::infrastructure::services::face_geometry).

use std::path::Path;

use image::RgbImage;
use image::imageops::{self, FilterType};

use super::catalog::{FaceKind, FaceSet};
use super::engine::Model;
use crate::domain::entities::face::{BoundingBox, DetectedFace};
use crate::infrastructure::services::face_geometry as geom;

/// Side of the detector's square input.
const DET: u32 = 640;
const STRIDES: [u32; 3] = [8, 16, 32];
const NMS_IOU: f32 = 0.4;
/// Smaller faces (pixels of the photo) have no usable vector.
const MIN_FACE_PX: f32 = 32.0;
/// Bounds the work on a crowd.
const MAX_FACES: usize = 64;

pub struct FaceFinder {
    detector: Model,
    embedder: Model,
    kind: FaceKind,
    dim: usize,
}

impl FaceFinder {
    pub fn load(dir: &Path, set: &FaceSet) -> Result<Self, String> {
        let (det, face) = (DET as usize, geom::ALIGN_SIZE as usize);
        Ok(Self {
            detector: Model::image(&dir.join(set.detector.name), det, det)?,
            embedder: Model::image(&dir.join(set.embedder.name), face, face)?,
            kind: set.kind,
            dim: set.dim,
        })
    }

    pub fn find(&self, img: &RgbImage) -> Result<Vec<DetectedFace>, String> {
        let (w, h) = (img.width() as f32, img.height() as f32);
        let mut faces = Vec::new();
        for d in self.detect(img)?.into_iter().take(MAX_FACES) {
            let (fw, fh) = (d.bbox[2] - d.bbox[0], d.bbox[3] - d.bbox[1]);
            if fw < MIN_FACE_PX || fh < MIN_FACE_PX {
                continue;
            }
            let inverse = geom::similarity_transform_inverse(&d.kps, &geom::ARCFACE_TEMPLATE);
            let upright = geom::warp_to_aligned(img, &inverse);
            let left = (d.bbox[0] / w).clamp(0.0, 1.0);
            let top = (d.bbox[1] / h).clamp(0.0, 1.0);
            faces.push(DetectedFace {
                bbox: BoundingBox {
                    x: left,
                    y: top,
                    w: (d.bbox[2] / w).clamp(left, 1.0) - left,
                    h: (d.bbox[3] / h).clamp(top, 1.0) - top,
                },
                det_score: d.score,
                quality: Some(geom::laplacian_variance(&upright)),
                embedding: self.embed(&upright)?,
            });
        }
        Ok(faces)
    }

    fn embed(&self, upright: &RgbImage) -> Result<Vec<f32>, String> {
        let input = match self.kind {
            // SFace carries its normalisation inside the model.
            FaceKind::YunetSface => geom::chw_normalized(upright, 0.0, 1.0),
            FaceKind::ScrfdArcface => geom::chw_normalized(upright, 127.5, 1.0 / 127.5),
        };
        let side = geom::ALIGN_SIZE as usize;
        let mut v = self
            .embedder
            .run_image(side, side, input)?
            .into_iter()
            .next()
            .filter(|v| v.len() == self.dim)
            .ok_or("the face model gave a vector of the wrong length")?;
        geom::l2_normalize(&mut v);
        Ok(v)
    }

    /// Faces in photo pixels, best first.
    fn detect(&self, img: &RgbImage) -> Result<Vec<geom::Detection>, String> {
        let (nw, nh, scale) = geom::letterbox(img.width(), img.height(), DET);
        let small = imageops::resize(img, nw.max(1), nh.max(1), FilterType::Triangle);
        let mut canvas = RgbImage::new(DET, DET);
        imageops::replace(&mut canvas, &small, 0, 0);
        let input = match self.kind {
            FaceKind::YunetSface => bgr(&canvas),
            FaceKind::ScrfdArcface => geom::chw_normalized(&canvas, 127.5, 1.0 / 128.0),
        };
        let out = self.detector.run_image(DET as usize, DET as usize, input)?;
        let mut found = Vec::new();
        for (i, stride) in STRIDES.into_iter().enumerate() {
            let level = |kind: usize| {
                out.get(kind * STRIDES.len() + i)
                    .map(Vec::as_slice)
                    .ok_or("the face detector has too few outputs")
            };
            match self.kind {
                FaceKind::YunetSface => {
                    decode_yunet(
                        level(0)?,
                        level(1)?,
                        level(2)?,
                        level(3)?,
                        stride,
                        &mut found,
                    );
                }
                FaceKind::ScrfdArcface => {
                    let pixels =
                        |v: &[f32]| -> Vec<f32> { v.iter().map(|d| d * stride as f32).collect() };
                    geom::decode_stride(
                        level(0)?,
                        &pixels(level(1)?),
                        Some(&pixels(level(2)?)),
                        stride,
                        DET / stride,
                        DET / stride,
                        2,
                        self.kind.min_score(),
                        &mut found,
                    );
                }
            }
        }
        for d in &mut found {
            d.bbox.iter_mut().for_each(|v| *v /= scale);
            d.kps.iter_mut().flatten().for_each(|v| *v /= scale);
        }
        Ok(geom::nms(found, NMS_IOU))
    }
}

/// `NCHW` in OpenCV's channel order, 0…255.
fn bgr(img: &RgbImage) -> Vec<f32> {
    let rgb = geom::chw_normalized(img, 0.0, 1.0);
    let (r, gb) = rgb.split_at(rgb.len() / 3);
    let (g, b) = gb.split_at(r.len());
    [b, g, r].concat()
}

/// One level of YuNet's output: per cell a class and an object score, a box
/// (centre offset, log size) and five points, all in units of the stride.
fn decode_yunet(
    class: &[f32],
    object: &[f32],
    boxes: &[f32],
    points: &[f32],
    stride: u32,
    out: &mut Vec<geom::Detection>,
) {
    let (cols, s) = ((DET / stride) as usize, stride as f32);
    let cells = class
        .iter()
        .zip(object)
        .zip(boxes.as_chunks::<4>().0)
        .zip(points.as_chunks::<10>().0);
    for (i, (((class, object), b), p)) in cells.enumerate() {
        let score = (class.clamp(0.0, 1.0) * object.clamp(0.0, 1.0)).sqrt();
        if score < FaceKind::YunetSface.min_score() {
            continue;
        }
        let (col, row) = ((i % cols) as f32, (i / cols) as f32);
        let (cx, cy) = ((col + b[0]) * s, (row + b[1]) * s);
        let (w, h) = (b[2].exp() * s, b[3].exp() * s);
        out.push(geom::Detection {
            bbox: [cx - w / 2.0, cy - h / 2.0, cx + w / 2.0, cy + h / 2.0],
            kps: std::array::from_fn(|k| [(p[2 * k] + col) * s, (p[2 * k + 1] + row) * s]),
            score,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_yunet_cell_becomes_a_box_around_its_centre() {
        let cells = 80 * 80;
        let (mut class, mut object) = (vec![0.0; cells], vec![0.0; cells]);
        let (mut boxes, mut points) = (vec![0.0; cells * 4], vec![0.0; cells * 10]);
        // Row 2, column 3 of the stride-8 level.
        let i = 2 * 80 + 3;
        (class[i], object[i]) = (0.9, 0.9);
        boxes[i * 4..i * 4 + 4].copy_from_slice(&[0.5, 0.5, 10f32.ln(), 5f32.ln()]);
        points[i * 10] = 1.0;
        let mut out = Vec::new();
        decode_yunet(&class, &object, &boxes, &points, 8, &mut out);
        assert_eq!(out.len(), 1);
        let d = &out[0];
        for (got, want) in d.bbox.iter().zip([-12.0, 0.0, 68.0, 40.0]) {
            assert!((got - want).abs() < 1e-3, "{:?}", d.bbox);
        }
        assert_eq!(d.kps[0], [32.0, 16.0]);
        assert!((d.score - 0.9).abs() < 1e-6);
    }

    #[test]
    fn opencv_models_get_blue_first() {
        let img = RgbImage::from_pixel(1, 1, image::Rgb([1, 2, 3]));
        assert_eq!(bgr(&img), [3.0, 2.0, 1.0]);
    }
}
