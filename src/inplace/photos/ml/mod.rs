//! The models themselves: what a photo shows, as numbers.
//!
//! Pure Rust from the ONNX file to the vector, so it runs inside the static
//! binary on an empty base image. Nothing here knows about files, accounts
//! or the database.

pub mod catalog;
pub mod clip;
mod engine;
pub mod faces;
mod tokenizer;
pub mod vocabulary;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use image::RgbImage;
use serde::{Deserialize, Serialize};

use crate::domain::entities::face::DetectedFace;
use crate::infrastructure::services::exif_service::{ExifService, apply_orientation};
use crate::infrastructure::services::image_decode::decode_bounded;
use catalog::{ClipSet, FaceSet};
use clip::{ImageEncoder, SentenceEncoder};
use faces::FaceFinder;

/// Which sets a model directory holds; written by `fetch-models`.
const MANIFEST: &str = "models.json";
/// Loaded models take hundreds of megabytes. They are dropped when nothing
/// has used them for this long.
const IDLE: Duration = Duration::from_secs(300);
/// Longest side a photo is analysed at. Faces a 12 MP photo shows at a
/// usable size are still large enough here, and every later step is cheaper.
const WORK_SIDE: u32 = 2048;

/// The ids of the models that produce the results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelIds {
    /// The space photos and sentences share, given by the image encoder.
    /// Photos stay known when only the text encoder changes.
    pub clip: String,
    /// The text encoder: the id of the installed [`ClipSet`].
    pub text: String,
    /// None: no face models installed.
    pub faces: Option<String>,
}

/// What the models say about one photo.
#[derive(Debug, Clone)]
pub struct Analysis {
    /// Unit vector in CLIP's space.
    pub embedding: Vec<f32>,
    pub faces: Vec<DetectedFace>,
}

#[derive(Debug)]
pub enum MlError {
    /// This photo cannot be analysed, now or later (format, damage).
    Unsupported(String),
    /// Nothing wrong with the photo: the models or the worker cannot be
    /// reached. Try again later.
    Unavailable(String),
}

impl std::fmt::Display for MlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported(e) | Self::Unavailable(e) => f.write_str(e),
        }
    }
}

/// A model that is loaded at first use and dropped when idle.
struct Lazy<T>(Mutex<Option<(Arc<T>, Instant)>>);

impl<T> Lazy<T> {
    const fn new() -> Self {
        Self(Mutex::new(None))
    }

    fn get(&self, load: impl FnOnce() -> Result<T, String>) -> Result<Arc<T>, MlError> {
        // Held while loading: a second caller waits instead of loading the
        // same half gigabyte again.
        let mut slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let model = match slot.take() {
            Some((model, _)) => model,
            None => Arc::new(load().map_err(MlError::Unavailable)?),
        };
        *slot = Some((model.clone(), Instant::now()));
        Ok(model)
    }

    fn drop_idle(&self, idle: Duration) {
        let mut slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.as_ref().is_some_and(|(_, used)| used.elapsed() > idle) {
            *slot = None;
        }
    }
}

/// The models of one directory. All methods block for as long as the CPU
/// needs; call them from a blocking thread.
pub struct Models {
    dir: PathBuf,
    clip: &'static ClipSet,
    faces: Option<&'static FaceSet>,
    image_encoder: Lazy<ImageEncoder>,
    sentence_encoder: Lazy<SentenceEncoder>,
    face_finder: Lazy<FaceFinder>,
}

impl Models {
    /// The sets `dir` holds. `Ok(None)`: no models installed.
    pub fn open(dir: &Path) -> Result<Option<Self>, String> {
        let path = dir.join(MANIFEST);
        let json = match std::fs::read(&path) {
            Ok(json) => json,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        let ids: ModelIds =
            serde_json::from_slice(&json).map_err(|e| format!("{}: {e}", path.display()))?;
        let clip = catalog::clip_set(&ids.text)
            .ok_or_else(|| format!("{}: unknown set {}", path.display(), ids.text))?;
        let faces = ids
            .faces
            .map(|id| {
                catalog::face_set(&id)
                    .ok_or_else(|| format!("{}: unknown set {id}", path.display()))
            })
            .transpose()?;
        let needed = clip
            .files()
            .into_iter()
            .chain(faces.into_iter().flat_map(|f| [f.detector, f.embedder]));
        for file in needed {
            if !dir.join(file.name).is_file() {
                return Err(format!("{} is missing in {}", file.name, dir.display()));
            }
        }
        Ok(Some(Self {
            dir: dir.to_owned(),
            clip,
            faces,
            image_encoder: Lazy::new(),
            sentence_encoder: Lazy::new(),
            face_finder: Lazy::new(),
        }))
    }

    pub fn write_manifest(dir: &Path, ids: &ModelIds) -> std::io::Result<()> {
        std::fs::write(dir.join(MANIFEST), serde_json::to_vec_pretty(ids)?)
    }

    pub fn ids(&self) -> ModelIds {
        ModelIds {
            clip: self.clip.space.to_owned(),
            text: self.clip.id.to_owned(),
            faces: self.faces.map(|f| f.id.to_owned()),
        }
    }

    pub fn analyze(&self, bytes: &[u8], with_faces: bool) -> Result<Analysis, MlError> {
        let img = open_photo(bytes)?;
        let embedding = self
            .image_encoder
            .get(|| ImageEncoder::load(&self.dir, self.clip))?
            .embed(&img)
            .map_err(MlError::Unavailable)?;
        let faces = match self.faces.filter(|_| with_faces) {
            Some(set) => self
                .face_finder
                .get(|| FaceFinder::load(&self.dir, set))?
                .find(&img)
                .map_err(MlError::Unavailable)?,
            None => Vec::new(),
        };
        Ok(Analysis { embedding, faces })
    }

    pub fn embed_texts(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, MlError> {
        let encoder = self
            .sentence_encoder
            .get(|| SentenceEncoder::load(&self.dir, self.clip))?;
        texts
            .iter()
            .map(|t| encoder.embed(t).map_err(MlError::Unavailable))
            .collect()
    }

    /// Give the memory of unused models back. Called from a timer.
    pub fn drop_idle(&self) {
        self.image_encoder.drop_idle(IDLE);
        self.sentence_encoder.drop_idle(IDLE);
        self.face_finder.drop_idle(IDLE);
    }
}

/// Decode, turn upright as the camera recorded it, and shrink.
fn open_photo(bytes: &[u8]) -> Result<RgbImage, MlError> {
    let img = decode_bounded(bytes).map_err(|e| MlError::Unsupported(e.to_string()))?;
    if img.width() == 0 || img.height() == 0 {
        return Err(MlError::Unsupported("the image is empty".into()));
    }
    let img = if img.width().max(img.height()) > WORK_SIDE {
        img.thumbnail(WORK_SIDE, WORK_SIDE)
    } else {
        img
    };
    let orientation = ExifService::extract(bytes).and_then(|m| m.orientation);
    Ok(apply_orientation(img, orientation.unwrap_or(1)).into_rgb8())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_is_loaded_once_and_dropped_when_idle() {
        let lazy = Lazy::new();
        assert_eq!(*lazy.get(|| Ok(1)).unwrap(), 1);
        assert_eq!(*lazy.get(|| Ok(2)).unwrap(), 1);
        lazy.drop_idle(Duration::from_secs(60));
        assert_eq!(*lazy.get(|| Ok(3)).unwrap(), 1);
        std::thread::sleep(Duration::from_millis(5));
        lazy.drop_idle(Duration::ZERO);
        assert_eq!(*lazy.get(|| Ok(4)).unwrap(), 4);
    }

    #[test]
    fn a_failed_load_is_tried_again() {
        let lazy: Lazy<u8> = Lazy::new();
        assert!(matches!(
            lazy.get(|| Err("gone".into())),
            Err(MlError::Unavailable(_))
        ));
        assert_eq!(*lazy.get(|| Ok(7)).unwrap(), 7);
    }

    #[test]
    fn a_directory_without_models_is_not_an_error_but_a_broken_one_is() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Models::open(dir.path()).unwrap().is_none());
        let mut ids = ModelIds {
            clip: catalog::CLIP_SETS[0].space.into(),
            text: catalog::CLIP_SETS[0].id.into(),
            faces: None,
        };
        Models::write_manifest(dir.path(), &ids).unwrap();
        assert!(
            Models::open(dir.path())
                .err()
                .unwrap()
                .contains("is missing")
        );
        ids.text = "nonsense".into();
        Models::write_manifest(dir.path(), &ids).unwrap();
        assert!(
            Models::open(dir.path())
                .err()
                .unwrap()
                .contains("unknown set")
        );
    }

    #[test]
    fn something_that_is_no_photo_is_unsupported() {
        assert!(matches!(open_photo(b"nope"), Err(MlError::Unsupported(_))));
    }
}
