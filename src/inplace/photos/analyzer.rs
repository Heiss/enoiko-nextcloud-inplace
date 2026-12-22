//! The port between the catalogue and the models, with its two adapters:
//! the models in this process, and a worker reached over HTTP. For one set
//! of models both give the same numbers, so switching keeps the index.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::OnceCell;

use super::config::{Config, Mode};
use super::ml::{Analysis, MlError, ModelIds, Models};
use crate::domain::entities::face::{BoundingBox, DetectedFace};

#[async_trait]
pub trait PhotoAnalyzer: Send + Sync + 'static {
    async fn models(&self) -> Result<ModelIds, MlError>;
    async fn analyze(&self, photo: bytes::Bytes, faces: bool) -> Result<Analysis, MlError>;
    async fn embed_texts(&self, texts: Vec<String>) -> Result<Vec<Vec<f32>>, MlError>;
}

/// The analyzer the settings ask for. `Ok(None)`: off, or no models yet.
pub fn from_config(config: &Config) -> Result<Option<Arc<dyn PhotoAnalyzer>>, String> {
    match config.mode {
        Mode::Off => Ok(None),
        Mode::Builtin => {
            Ok(Models::open(&config.models_dir)?.map(|m| Arc::new(InProcess::new(m)) as _))
        }
        Mode::Worker => {
            let url = config
                .worker_url
                .as_deref()
                .ok_or("ENOIKO_PHOTO_ML=worker needs ENOIKO_PHOTO_ML_WORKER_URL")?;
            let token = config
                .worker_token
                .clone()
                .ok_or("ENOIKO_PHOTO_ML=worker needs ENOIKO_PHOTO_ML_WORKER_TOKEN")?;
            Ok(Some(Arc::new(Remote::new(url, token)?)))
        }
    }
}

// ─── in this process ─────────────────────────────────────────────────────

pub struct InProcess(Arc<Models>);

impl InProcess {
    pub fn new(models: Models) -> Self {
        let models = Arc::new(models);
        let weak = Arc::downgrade(&models);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(60));
            loop {
                tick.tick().await;
                let Some(models) = weak.upgrade() else { return };
                models.drop_idle();
            }
        });
        Self(models)
    }

    async fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Models) -> Result<T, MlError> + Send + 'static,
    ) -> Result<T, MlError> {
        let models = self.0.clone();
        tokio::task::spawn_blocking(move || work(&models))
            .await
            // A photo that makes a decoder panic would do so every time.
            .unwrap_or_else(|e| Err(MlError::Unsupported(format!("analysis crashed: {e}"))))
    }
}

#[async_trait]
impl PhotoAnalyzer for InProcess {
    async fn models(&self) -> Result<ModelIds, MlError> {
        Ok(self.0.ids())
    }

    async fn analyze(&self, photo: bytes::Bytes, faces: bool) -> Result<Analysis, MlError> {
        self.blocking(move |m| m.analyze(&photo, faces)).await
    }

    async fn embed_texts(&self, texts: Vec<String>) -> Result<Vec<Vec<f32>>, MlError> {
        self.blocking(move |m| m.embed_texts(&texts)).await
    }
}

// ─── a worker ────────────────────────────────────────────────────────────

/// The worker protocol. `enoiko photos worker` serves it; a worker with a
/// GPU can be written in anything that speaks it.
///
/// * `GET /v1/models` → [`ModelIds`]
/// * `POST /v1/photo?faces=true`, the file as body → [`PhotoAnswer`];
///   422 when the photo cannot be analysed
/// * `POST /v1/texts`, a JSON array of strings → a JSON array of vectors
///
/// Every request carries `Authorization: Bearer <token>`.
#[derive(Debug, Serialize, Deserialize)]
pub struct PhotoAnswer {
    pub embedding: Vec<f32>,
    pub faces: Vec<FaceAnswer>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct FaceAnswer {
    /// `[x, y, width, height]`, shares of the upright photo.
    pub bbox: [f32; 4],
    pub score: f32,
    pub quality: Option<f32>,
    pub embedding: Vec<f32>,
}

impl From<Analysis> for PhotoAnswer {
    fn from(a: Analysis) -> Self {
        let face = |f: DetectedFace| FaceAnswer {
            bbox: [f.bbox.x, f.bbox.y, f.bbox.w, f.bbox.h],
            score: f.det_score,
            quality: f.quality,
            embedding: f.embedding,
        };
        Self {
            embedding: a.embedding,
            faces: a.faces.into_iter().map(face).collect(),
        }
    }
}

impl From<PhotoAnswer> for Analysis {
    fn from(a: PhotoAnswer) -> Self {
        let face = |f: FaceAnswer| DetectedFace {
            bbox: BoundingBox::from_slice(&f.bbox),
            det_score: f.score,
            quality: f.quality,
            embedding: f.embedding,
        };
        Self {
            embedding: a.embedding,
            faces: a.faces.into_iter().map(face).collect(),
        }
    }
}

pub struct Remote {
    base: String,
    token: String,
    http: reqwest::Client,
    models: OnceCell<ModelIds>,
}

impl Remote {
    pub fn new(url: &str, token: String) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(120))
            // The token and the photos go to this address and no other.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            base: url.trim_end_matches('/').to_owned(),
            token,
            http,
            models: OnceCell::new(),
        })
    }

    async fn call<T: serde::de::DeserializeOwned>(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<T, MlError> {
        let unavailable = |e: reqwest::Error| MlError::Unavailable(format!("photo worker: {e}"));
        let response = request
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(unavailable)?;
        if response.status() == reqwest::StatusCode::UNPROCESSABLE_ENTITY {
            let why = response.text().await.unwrap_or_default();
            return Err(MlError::Unsupported(why));
        }
        response
            .error_for_status()
            .map_err(unavailable)?
            .json()
            .await
            .map_err(unavailable)
    }
}

#[async_trait]
impl PhotoAnalyzer for Remote {
    async fn models(&self) -> Result<ModelIds, MlError> {
        self.models
            .get_or_try_init(|| self.call(self.http.get(format!("{}/v1/models", self.base))))
            .await
            .cloned()
    }

    async fn analyze(&self, photo: bytes::Bytes, faces: bool) -> Result<Analysis, MlError> {
        let url = format!("{}/v1/photo?faces={faces}", self.base);
        let answer: PhotoAnswer = self.call(self.http.post(url).body(photo)).await?;
        Ok(answer.into())
    }

    async fn embed_texts(&self, texts: Vec<String>) -> Result<Vec<Vec<f32>>, MlError> {
        let n = texts.len();
        let url = format!("{}/v1/texts", self.base);
        let vectors: Vec<Vec<f32>> = self.call(self.http.post(url).json(&texts)).await?;
        if vectors.len() != n {
            return Err(MlError::Unavailable(
                "photo worker: wrong number of vectors".into(),
            ));
        }
        Ok(vectors)
    }
}
