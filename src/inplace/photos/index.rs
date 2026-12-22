//! The background loop: take a file from the queue, look at it, keep what
//! was found. Every step can be repeated, so a crash loses nothing.

use std::sync::Arc;
use std::time::Duration;

use sqlx::PgPool;
use tokio::task::JoinSet;
use uuid::Uuid;

use super::analyzer::PhotoAnalyzer;
use super::config::Config;
use super::ml::{Analysis, MlError, ModelIds};
use super::search::{pack, unpack};
use super::store::{self, Content, Job};
use super::tags::{self, Tagger};
use super::worker::MAX_PHOTO_BYTES;
use crate::application::ports::face_ports::FaceRepository;
use crate::application::services::people_service::PeopleService;
use crate::common::di::AppState;
use crate::domain::entities::face::{BoundingBox, DetectedFace, Face};
use crate::infrastructure::repositories::pg::FacePgRepository;
use crate::infrastructure::services::blob_handler::BlobHandler;

/// Pause when the queue is empty.
const REST: Duration = Duration::from_secs(10);
/// Pause when the models cannot be reached.
const OUTAGE: Duration = Duration::from_secs(60);
const SWEEP: Duration = Duration::from_secs(24 * 3600);
/// A photo that failed this often for no known reason is given up.
const MAX_ATTEMPTS: i32 = 5;
/// Old and new box of one face overlap at least this much.
const SAME_FACE_IOU: f32 = 0.5;

#[derive(Clone)]
pub struct Indexer(Arc<Inner>);

struct Inner {
    pool: Arc<PgPool>,
    blobs: Arc<BlobHandler>,
    analyzer: Arc<dyn PhotoAnalyzer>,
    faces: FacePgRepository,
    people: Option<Arc<PeopleService>>,
    tagger: Tagger,
    config: Config,
}

#[derive(Debug)]
pub(super) enum Failure {
    /// The models are out of reach: every other photo would fail too.
    Outage(String),
    /// Something about this photo; perhaps better next time.
    Photo(String),
}

impl From<sqlx::Error> for Failure {
    fn from(e: sqlx::Error) -> Self {
        Self::Photo(format!("database: {e}"))
    }
}

impl From<MlError> for Failure {
    fn from(e: MlError) -> Self {
        Self::Outage(e.to_string())
    }
}

impl From<crate::common::errors::DomainError> for Failure {
    fn from(e: crate::common::errors::DomainError) -> Self {
        Self::Photo(e.to_string())
    }
}

impl Indexer {
    pub fn new(
        state: &AppState,
        pool: Arc<PgPool>,
        analyzer: Arc<dyn PhotoAnalyzer>,
        config: Config,
    ) -> Self {
        Self::with(
            pool,
            state.core.blob_handler.clone(),
            state.people_service.clone(),
            analyzer,
            config,
        )
    }

    pub(super) fn with(
        pool: Arc<PgPool>,
        blobs: Arc<BlobHandler>,
        people: Option<Arc<PeopleService>>,
        analyzer: Arc<dyn PhotoAnalyzer>,
        config: Config,
    ) -> Self {
        Self(Arc::new(Inner {
            faces: FacePgRepository::new(pool.clone()),
            tagger: Tagger::new(config.tags, analyzer.clone()),
            pool,
            blobs,
            people,
            analyzer,
            config,
        }))
    }

    pub fn spawn(self) {
        tokio::spawn(async move {
            let models = self.connect().await;
            tracing::info!(
                target: "oxicloud::photos",
                clip = %models.clip, text = %models.text, faces = ?models.faces, parallel = self.0.config.parallel,
                "photo catalogue started"
            );
            self.run(&models).await;
        });
    }

    /// Learn which models answer, however long a worker takes to come up.
    async fn connect(&self) -> ModelIds {
        loop {
            let error = match self.models().await {
                Ok(models) => match store::enable(&self.0.pool, &models).await {
                    Ok(()) => return models,
                    Err(e) => e.to_string(),
                },
                Err(e) => e.to_string(),
            };
            tracing::warn!(target: "oxicloud::photos", "photo catalogue waits: {error}");
            tokio::time::sleep(OUTAGE).await;
        }
    }

    /// The models in use: the face models only when faces are wanted.
    async fn models(&self) -> Result<ModelIds, MlError> {
        let mut models = self.0.analyzer.models().await?;
        if !self.0.config.faces {
            models.faces = None;
        }
        Ok(models)
    }

    async fn run(&self, models: &ModelIds) {
        let mut swept = tokio::time::Instant::now();
        loop {
            let pause = match self.round(models).await {
                Ok(true) => Duration::ZERO,
                Ok(false) => REST,
                Err(e) => {
                    tracing::warn!(target: "oxicloud::photos", "photo catalogue pauses: {e:?}");
                    OUTAGE
                }
            };
            if swept.elapsed() > SWEEP {
                swept = tokio::time::Instant::now();
                if let Err(e) = store::sweep(&self.0.pool).await {
                    tracing::warn!(target: "oxicloud::photos", "photo sweep: {e}");
                }
            }
            tokio::time::sleep(pause).await;
        }
    }

    /// One batch. False when there was nothing to do.
    pub(super) async fn round(&self, models: &ModelIds) -> Result<bool, Failure> {
        let parallel = self.0.config.parallel;
        let jobs = store::claim(&self.0.pool, (parallel * 4) as i64).await?;
        if jobs.is_empty() {
            // Group faces when the queue is empty, not after each photo.
            return Ok(store::backfill_step(&self.0.pool).await? || self.group_people().await?);
        }
        let mut jobs = jobs.into_iter();
        let mut running = JoinSet::new();
        let mut outage = None;
        loop {
            while running.len() < parallel
                && let Some(job) = jobs.next()
            {
                let (this, models) = (self.clone(), models.clone());
                let down = outage.is_some();
                running.spawn(async move { this.settle(&job, &models, down).await });
            }
            match running.join_next().await {
                None => break,
                Some(Ok(Ok(()))) => {}
                Some(Ok(Err(e))) => outage = Some(e),
                Some(Err(e)) => {
                    tracing::error!(target: "oxicloud::photos", "photo indexing crashed: {e}");
                }
            }
        }
        outage.map_or(Ok(true), Err)
    }

    /// Work on one file and settle its place in the queue. An error means
    /// that nothing works at the moment.
    async fn settle(&self, job: &Job, models: &ModelIds, down: bool) -> Result<(), Failure> {
        let pool = &self.0.pool;
        if down {
            store::postpone(pool, job, OUTAGE.as_secs() as i32, false).await?;
            return Ok(());
        }
        match self.index(job, models).await {
            Ok(()) => store::finish(pool, job).await?,
            Err(Failure::Outage(e)) => {
                store::postpone(pool, job, OUTAGE.as_secs() as i32, false).await?;
                return Err(Failure::Outage(e));
            }
            Err(Failure::Photo(e)) if job.attempts >= MAX_ATTEMPTS => {
                tracing::warn!(
                    target: "oxicloud::photos", file_id = %job.file_id,
                    "photo given up after {} attempts: {e}", job.attempts
                );
                store::finish(pool, job).await?;
            }
            Err(Failure::Photo(e)) => {
                tracing::info!(
                    target: "oxicloud::photos", file_id = %job.file_id, "photo put back: {e}"
                );
                store::postpone(pool, job, 60 * 4_i32.pow(job.attempts.max(0) as u32), true)
                    .await?;
            }
        }
        Ok(())
    }

    async fn index(&self, job: &Job, models: &ModelIds) -> Result<(), Failure> {
        let known = store::content(&self.0.pool, &job.blob_hash)
            .await?
            .filter(|c| c.clip_model == models.clip && c.face_model == models.faces);
        let owned = job.owner.filter(|_| models.faces.is_some());
        if let Some(content) = known {
            let done = match owned {
                Some(owner) if content.face_count > 0 => self.share_faces(job, owner).await?,
                _ => true,
            };
            if done {
                return self.tag(job, models, &content).await;
            }
        }
        let (content, faces) = self.analyze(job, models).await?;
        if let Some(owner) = owned {
            self.keep_faces(job, owner, faces).await?;
        }
        self.tag(job, models, &content).await
    }

    async fn analyze(
        &self,
        job: &Job,
        models: &ModelIds,
    ) -> Result<(Content, Vec<DetectedFace>), Failure> {
        let size = self.0.blobs.blob_size(&job.blob_hash).await?;
        let result = if size > MAX_PHOTO_BYTES as u64 {
            Err(MlError::Unsupported("the file is too large".into()))
        } else {
            let bytes = self.0.blobs.read_blob_bytes(&job.blob_hash).await?;
            self.0.analyzer.analyze(bytes, models.faces.is_some()).await
        };
        let (analysis, refusal) = match result {
            Ok(a) => (Some(a), None),
            Err(MlError::Unsupported(e)) => (None, Some(e)),
            Err(e) => return Err(e.into()),
        };
        let (embedding, faces) = match analysis {
            Some(Analysis { embedding, faces }) => (Some(pack(&embedding)), faces),
            None => (None, Vec::new()),
        };
        let content = Content {
            clip_model: models.clip.clone(),
            face_model: models.faces.clone(),
            embedding,
            face_count: faces.len() as i32,
        };
        store::save_content(&self.0.pool, &job.blob_hash, &content, refusal.as_deref()).await?;
        Ok((content, faces))
    }

    async fn tag(&self, job: &Job, models: &ModelIds, content: &Content) -> Result<(), Failure> {
        let names = match content.embedding.as_deref().and_then(unpack) {
            Some(v) => self.0.tagger.names(&self.0.pool, &models.text, &v).await?,
            None => Vec::new(),
        };
        tags::apply(&self.0.pool, job.file_id, &job.blob_hash, &names).await?;
        Ok(())
    }

    /// Replace a file's faces. A face at the same place keeps its person,
    /// so names survive a change of models.
    async fn keep_faces(
        &self,
        job: &Job,
        owner: Uuid,
        found: Vec<DetectedFace>,
    ) -> Result<(), Failure> {
        let before = self.0.faces.face_boxes_for_file(job.file_id, owner).await?;
        let faces: Vec<Face> = found
            .into_iter()
            .map(|f| Face {
                id: Uuid::new_v4(),
                file_id: job.file_id,
                user_id: owner,
                person_id: before
                    .iter()
                    .filter(|b| overlap(&b.bbox, &f.bbox) >= SAME_FACE_IOU)
                    .find_map(|b| b.person_id),
                bbox: f.bbox,
                det_score: f.det_score,
                quality: f.quality,
                embedding: f.embedding,
                blob_hash: Some(job.blob_hash.clone()),
                created_at: chrono::Utc::now(),
            })
            .collect();
        self.0.faces.delete_faces_for_file(job.file_id).await?;
        self.0.faces.save_faces(&faces).await?;
        if !faces.is_empty() || !before.is_empty() {
            store::want_people(&self.0.pool, owner).await?;
        }
        Ok(())
    }

    /// The content was analysed for another file: copy that file's faces.
    /// False when there are none left to copy.
    async fn share_faces(&self, job: &Job, owner: Uuid) -> Result<bool, Failure> {
        let has: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM faces.faces WHERE file_id = $1 AND blob_hash = $2)",
        )
        .bind(job.file_id)
        .bind(&job.blob_hash)
        .fetch_one(self.0.pool.as_ref())
        .await?;
        if has {
            return Ok(true);
        }
        let mut tx = self.0.pool.begin().await?;
        sqlx::query("DELETE FROM faces.faces WHERE file_id = $1")
            .bind(job.file_id)
            .execute(&mut *tx)
            .await?;
        // The person is copied within one account only.
        let copied = sqlx::query(
            "INSERT INTO faces.faces
                 (file_id, user_id, person_id, bbox, det_score, quality, embedding, blob_hash)
             SELECT $1, $2, CASE WHEN user_id = $2 THEN person_id END,
                    bbox, det_score, quality, embedding, blob_hash
               FROM faces.faces
              WHERE file_id = (SELECT file_id FROM faces.faces
                                WHERE blob_hash = $3 AND file_id <> $1
                                ORDER BY user_id = $2 DESC LIMIT 1)",
        )
        .bind(job.file_id)
        .bind(owner)
        .bind(&job.blob_hash)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        if copied > 0 {
            store::want_people(&self.0.pool, owner).await?;
        }
        Ok(copied > 0)
    }

    /// Group the faces of one account into people. False: none is due.
    async fn group_people(&self) -> Result<bool, Failure> {
        let Some(people) = self.0.people.clone() else {
            return Ok(false);
        };
        let mut tx = self.0.pool.begin().await?;
        let Some(user) = store::take_people(&mut tx).await? else {
            return Ok(false);
        };
        // Compares every pair of faces: seconds of CPU for a large library,
        // not on a thread that serves requests.
        let handle = tokio::runtime::Handle::current();
        let created = tokio::task::spawn_blocking(move || handle.block_on(people.recluster(user)))
            .await
            .map_err(|e| Failure::Photo(format!("grouping faces crashed: {e}")))??;
        tx.commit().await?;
        tracing::debug!(target: "oxicloud::photos", user_id = %user, created, "faces grouped");
        Ok(true)
    }
}

/// Intersection over union.
fn overlap(a: &BoundingBox, b: &BoundingBox) -> f32 {
    let corners = |r: &BoundingBox| [r.x, r.y, r.x + r.w, r.y + r.h];
    crate::infrastructure::services::face_geometry::iou(&corners(a), &corners(b))
}
