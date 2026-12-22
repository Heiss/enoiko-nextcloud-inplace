//! `enoiko photos worker`: the models behind HTTP, for an installation that
//! wants their load on another machine. Needs no database. The protocol is
//! described at [`super::analyzer::PhotoAnswer`].

use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Query, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;

use super::analyzer::{PhotoAnalyzer, PhotoAnswer};
use super::ml::{MlError, ModelIds};

/// Largest photo file accepted.
pub const MAX_PHOTO_BYTES: usize = 256 * 1024 * 1024;
/// Most sentences in one request.
const MAX_TEXTS: usize = 1024;

struct Worker {
    analyzer: Arc<dyn PhotoAnalyzer>,
    token: String,
    slots: Semaphore,
}

pub fn router(analyzer: Arc<dyn PhotoAnalyzer>, token: String, parallel: usize) -> Router {
    let worker = Arc::new(Worker {
        analyzer,
        token,
        slots: Semaphore::new(parallel),
    });
    Router::new()
        .route("/v1/models", get(models))
        .route("/v1/photo", post(photo))
        .route("/v1/texts", post(texts))
        .layer(DefaultBodyLimit::max(MAX_PHOTO_BYTES))
        .layer(middleware::from_fn_with_state(worker.clone(), authenticate))
        .with_state(worker)
}

async fn authenticate(State(worker): State<Arc<Worker>>, req: Request, next: Next) -> Response {
    let given = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or_default();
    if bool::from(given.as_bytes().ct_eq(worker.token.as_bytes())) {
        return next.run(req).await;
    }
    tracing::info!(
        target: "audit",
        event = "photo_worker.rejected",
        reason = "bad_token",
        path = %req.uri().path(),
        "👮🏻‍♂️ photo worker request without the right token"
    );
    StatusCode::UNAUTHORIZED.into_response()
}

fn refusal(e: MlError) -> Response {
    let status = match e {
        MlError::Unsupported(_) => StatusCode::UNPROCESSABLE_ENTITY,
        MlError::Unavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
    };
    (status, e.to_string()).into_response()
}

async fn models(State(worker): State<Arc<Worker>>) -> Result<Json<ModelIds>, Response> {
    worker.analyzer.models().await.map(Json).map_err(refusal)
}

#[derive(Deserialize)]
struct PhotoQuery {
    #[serde(default)]
    faces: bool,
}

async fn photo(
    State(worker): State<Arc<Worker>>,
    Query(query): Query<PhotoQuery>,
    body: bytes::Bytes,
) -> Result<Json<PhotoAnswer>, Response> {
    let _slot = worker.slots.acquire().await;
    let analysis = worker
        .analyzer
        .analyze(body, query.faces)
        .await
        .map_err(refusal)?;
    Ok(Json(analysis.into()))
}

async fn texts(
    State(worker): State<Arc<Worker>>,
    Json(texts): Json<Vec<String>>,
) -> Result<Json<Vec<Vec<f32>>>, Response> {
    if texts.len() > MAX_TEXTS {
        return Err(StatusCode::PAYLOAD_TOO_LARGE.into_response());
    }
    let _slot = worker.slots.acquire().await;
    let vectors = worker.analyzer.embed_texts(texts).await.map_err(refusal)?;
    Ok(Json(vectors))
}

#[cfg(test)]
mod tests {
    use super::super::analyzer::Remote;
    use super::super::ml::Analysis;
    use super::*;
    use crate::domain::entities::face::{BoundingBox, DetectedFace};

    struct Fake;

    #[async_trait::async_trait]
    impl PhotoAnalyzer for Fake {
        async fn models(&self) -> Result<ModelIds, MlError> {
            Ok(ModelIds {
                clip: "c".into(),
                text: "t".into(),
                faces: Some("f".into()),
            })
        }
        async fn analyze(&self, photo: bytes::Bytes, faces: bool) -> Result<Analysis, MlError> {
            if photo.is_empty() {
                return Err(MlError::Unsupported("empty".into()));
            }
            let face = DetectedFace {
                bbox: BoundingBox::from_slice(&[0.1, 0.2, 0.3, 0.4]),
                det_score: 0.9,
                quality: None,
                embedding: vec![0.6, 0.8],
            };
            Ok(Analysis {
                embedding: vec![photo.len() as f32],
                faces: if faces { vec![face] } else { vec![] },
            })
        }
        async fn embed_texts(&self, texts: Vec<String>) -> Result<Vec<Vec<f32>>, MlError> {
            Ok(texts.iter().map(|t| vec![t.len() as f32]).collect())
        }
    }

    async fn serve() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = router(Arc::new(Fake), "secret".into(), 1);
        tokio::spawn(async move { axum::serve(listener, app).await });
        url
    }

    /// Client and server are the two halves of one protocol: what the
    /// models say must arrive unchanged on the other side.
    #[tokio::test]
    async fn an_answer_survives_the_way_through_the_worker() {
        let remote = Remote::new(&serve().await, "secret".into()).unwrap();
        assert_eq!(remote.models().await.unwrap().clip, "c");
        let a = remote.analyze("abc".into(), true).await.unwrap();
        assert_eq!(a.embedding, [3.0]);
        assert_eq!(a.faces[0].embedding, [0.6, 0.8]);
        assert_eq!(a.faces[0].bbox.to_array(), [0.1, 0.2, 0.3, 0.4]);
        assert!(
            remote
                .analyze("abc".into(), false)
                .await
                .unwrap()
                .faces
                .is_empty()
        );
        let t = remote.embed_texts(vec!["ab".into()]).await.unwrap();
        assert_eq!(t, [[2.0]]);
    }

    #[tokio::test]
    async fn a_bad_photo_is_told_from_a_bad_worker() {
        let url = serve().await;
        let remote = Remote::new(&url, "secret".into()).unwrap();
        assert!(matches!(
            remote.analyze(bytes::Bytes::new(), true).await,
            Err(MlError::Unsupported(e)) if e == "empty"
        ));
        let stranger = Remote::new(&url, "guess".into()).unwrap();
        assert!(matches!(
            stranger.analyze("abc".into(), true).await,
            Err(MlError::Unavailable(_))
        ));
    }
}
