//! Previews as Nextcloud answers them (decision `nc-previews.md`): the same
//! sizes, the same types, at every address its clients ask.
//!
//! Upstream has three sizes of a picture, made when it is uploaded, all
//! JPEG on the Nextcloud surface, the largest 800 pixels. A photo looked at
//! on a phone or a screen was therefore blurred, and a picture that lets
//! the background through got a black one. Here a small preview of a photo is still
//! made from upstream's picture, which is quick on a small machine; a larger
//! one from the file itself, once, and kept beside upstream's.

pub(super) mod icons;
mod render;
mod routes;
mod size;

use std::sync::{Arc, LazyLock};

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures::TryStreamExt;
use image::DynamicImage;
use tokio::sync::Semaphore;

use crate::application::ports::thumbnail_ports::{ThumbnailFormat, ThumbnailSize};
use crate::common::di::AppState;
use crate::infrastructure::services::blob_handler::BlobHandler;
use crate::infrastructure::services::exif_service::ExifService;
use crate::infrastructure::services::thumbnail_service::ThumbnailService;
use crate::interfaces::api::handlers::file_handler::FileHandler;

use render::Written;
pub use routes::{by_id, declare_policies, non_spec_ops, preview, public_routes, routes};
pub use size::Wanted;

/// The largest document read for the picture inside.
const DOCUMENT_LIMIT: u64 = 128 << 20;
/// The largest picture read. One within upstream's limit of pixels is hardly
/// ever this long.
const PICTURE_LIMIT: u64 = 128 << 20;
/// How much of a photo is read for its size.
const START: u64 = 256 << 10;

/// Pictures taken apart at the same time: each can need 200 MB.
static AT_ONCE: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(2));

/// Where the preview of a file comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    Picture(Written),
    Text,
    /// A picture inside a ZIP file.
    Inside(&'static str),
    /// Only what upstream has of it.
    Still,
}

fn origin(mime: &str) -> Option<Origin> {
    Some(match mime {
        "image/jpeg" | "image/jpg" => Origin::Picture(Written::Jpeg),
        "image/png" | "image/bmp" | "image/x-ms-bmp" => Origin::Picture(Written::Png),
        "image/gif" => Origin::Picture(Written::Gif),
        "image/webp" => Origin::Picture(Written::WebP),
        "application/x-krita" => Origin::Inside("mergedimage.png"),
        m if m.starts_with("application/vnd.oasis.opendocument.") => {
            Origin::Inside("Thumbnails/thumbnail.png")
        }
        m if super::text_preview::handles(m) => Origin::Text,
        m if m.starts_with("video/") => Origin::Still,
        _ => return None,
    })
}

/// The type as Nextcloud names it, where Enoiko only knows that the file is
/// some file or some ZIP file.
pub fn type_of<'a>(mime: &'a str, name: &str) -> &'a str {
    let krita = matches!(mime, "application/octet-stream" | "application/zip")
        && name.to_ascii_lowercase().ends_with(".kra");
    if krita { "application/x-krita" } else { mime }
}

/// `nc:has-preview`: Nextcloud goes by the type, and an empty text has none.
/// Of a video only the list of its stills knows (`photo_props`).
pub fn has(mime: &str, name: &str, size: u64) -> bool {
    match origin(type_of(mime, name)) {
        None | Some(Origin::Still) => false,
        Some(Origin::Text) => size > 0,
        Some(_) => true,
    }
}

/// Content whose preview the caller may see; the asking is done.
pub struct Source {
    /// The file, where it is the file's content of now.
    pub file: Option<String>,
    pub hash: String,
    pub mime: String,
    pub size: u64,
}

/// `[]` with a status, Nextcloud's answer without a preview.
fn nothing(status: StatusCode) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
        "[]",
    )
        .into_response()
}

/// The preview, `304`, or, without one, `404` or the picture of the file's
/// type (`mimeFallback`).
pub async fn respond(
    state: &Arc<AppState>,
    source: &Source,
    wanted: Wanted,
    fallback: bool,
    headers: &HeaderMap,
) -> Response {
    if !wanted.is_valid() {
        return nothing(StatusCode::BAD_REQUEST);
    }
    let tag = etag(state, source, wanted).await;
    let known = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == "*" || v.split(',').any(|t| t.trim() == tag));
    let mut response = if known {
        StatusCode::NOT_MODIFIED.into_response()
    } else if let Some((as_, bytes)) = make(state, source, wanted).await {
        ([(header::CONTENT_TYPE, as_.mime())], Body::from(bytes)).into_response()
    } else if fallback {
        return icons::redirect(&source.mime);
    } else {
        return nothing(StatusCode::NOT_FOUND);
    };
    let h = response.headers_mut();
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(FileHandler::THUMBNAIL_CACHE_CONTROL),
    );
    if let Ok(tag) = HeaderValue::from_str(&tag) {
        h.insert(header::ETAG, tag);
    }
    response
}

/// Names the content and what was asked of it, before anything is made.
async fn etag(state: &AppState, source: &Source, w: Wanted) -> String {
    let of = match (&source.file, origin(&source.mime)) {
        // A still can be replaced without the video changing.
        (Some(file), Some(Origin::Still)) => {
            state
                .core
                .thumbnail_service
                .thumbnail_content_id(
                    file,
                    &source.hash,
                    ThumbnailSize::Large.into(),
                    ThumbnailFormat::Jpeg,
                    Some(&state.core.blob_handler),
                )
                .await
        }
        _ => source.hash.clone(),
    };
    let (x, y, a, c) = (w.x, w.y, u8::from(w.whole), u8::from(w.cover));
    format!("\"nc-{of}-{x}-{y}-{a}{c}\"")
}

async fn make(state: &AppState, source: &Source, wanted: Wanted) -> Option<(Written, Bytes)> {
    match origin(&source.mime)? {
        Origin::Text => {
            if source.size == 0 {
                return None;
            }
            let text = start(state, source, super::text_preview::READ_LIMIT).await?;
            let size = wanted.of(size::MAX, size::MAX);
            let bytes = blocking(move || {
                let text = String::from_utf8_lossy(&text);
                let page = super::text_preview::render(&text, size.0.max(size.1));
                render::preview(DynamicImage::ImageRgb8(page), size, Written::Png)
            });
            Some((Written::Png, bytes.await?))
        }
        Origin::Still => {
            let still = still(state, source).await?;
            let bytes = blocking(move || {
                let still = image::load_from_memory(&still).ok()?;
                let size = wanted.of(still.width(), still.height());
                render::preview(still, size, Written::Jpeg)
            });
            Some((Written::Jpeg, bytes.await?))
        }
        Origin::Picture(as_) => picture(state, source, wanted, as_).await,
        Origin::Inside(entry) => {
            let inside = inside(state, source, entry).await?;
            let bytes = blocking(move || draw(&inside, wanted, Written::Png));
            Some((Written::Png, bytes.await?))
        }
    }
}

/// The preview of a picture file: a small one of a photo from upstream's
/// picture of it, any other from the file, once.
async fn picture(
    state: &AppState,
    source: &Source,
    wanted: Wanted,
    as_: Written,
) -> Option<(Written, Bytes)> {
    if source.size > PICTURE_LIMIT {
        return None;
    }
    let blobs = &state.core.blob_handler;
    let head = start(state, source, START).await?;
    let mut full: Option<(u32, u32)> = blocking(move || shown(&head)).await;
    if full.is_none() && source.size > START {
        // The size can come after a long description of the colours.
        let _turn = AT_ONCE.acquire().await.ok()?;
        let file = blobs.read_blob_bytes(&source.hash).await.ok()?;
        full = blocking(move || shown(&file)).await;
    }
    let full = full?;
    let size = wanted.of(full.0, full.1);
    if as_ == Written::Jpeg
        && let Some(bytes) = from_upstreams(state, source, full, size).await
    {
        return Some((as_, bytes));
    }
    let variant = format!("nc-{}x{}.{}", size.0, size.1, as_.ext());
    if let Some(bytes) = kept(blobs, source, &variant).await {
        return Some((as_, bytes));
    }
    let _turn = AT_ONCE.acquire().await.ok()?;
    let file = blobs.read_blob_bytes(&source.hash).await.ok()?;
    let bytes: Bytes = blocking(move || draw(&file, wanted, as_)).await?;
    keep(blobs, source, &variant, as_, &bytes).await;
    Some((as_, bytes))
}

/// From upstream's largest picture of a photo, where that is enough.
async fn from_upstreams(
    state: &AppState,
    source: &Source,
    full: (u32, u32),
    size: (u32, u32),
) -> Option<Bytes> {
    let file = source.file.as_deref()?;
    let largest = ThumbnailSize::Large;
    if long_side(full, size) > largest.max_dimension() {
        return None;
    }
    let picture = state
        .core
        .thumbnail_service
        .get_cached_thumbnail(
            file,
            Some(&source.hash),
            largest.into(),
            ThumbnailFormat::Webp,
            Some(&state.core.blob_handler),
        )
        .await?;
    blocking(move || {
        let picture = image::load_from_memory(&picture).ok()?;
        render::preview(picture, size, Written::Jpeg)
    })
    .await
}

/// The picture a document carries, taken out once.
async fn inside(state: &AppState, source: &Source, entry: &'static str) -> Option<Bytes> {
    const VARIANT: &str = "nc-inside.png";
    if source.size > DOCUMENT_LIMIT {
        return None;
    }
    let blobs = &state.core.blob_handler;
    if let Some(bytes) = kept(blobs, source, VARIANT).await {
        return Some(bytes);
    }
    let _turn = AT_ONCE.acquire().await.ok()?;
    let file = blobs.read_blob_bytes(&source.hash).await.ok()?;
    let bytes: Bytes = blocking(move || {
        let picture = render::inside(&file, entry)?;
        draw(&picture, Wanted::LARGEST, Written::Png)
    })
    .await?;
    keep(blobs, source, VARIANT, Written::Png, &bytes).await;
    Some(bytes)
}

fn draw(file: &[u8], wanted: Wanted, as_: Written) -> Option<Vec<u8>> {
    let full = shown(file)?;
    let size = wanted.of(full.0, full.1);
    let picture = ThumbnailService::decode_oriented(file, long_side(full, size)).ok()?;
    render::preview(picture, size, as_)
}

/// How long the longer side of the whole picture is in a preview.
fn long_side((w, h): (u32, u32), to: (u32, u32)) -> u32 {
    let scale = (f64::from(to.0) / f64::from(w)).max(f64::from(to.1) / f64::from(h));
    (f64::from(w.max(h)) * scale).ceil() as u32
}

/// Kept beside upstream's thumbnails, which go when the content goes.
async fn kept(blobs: &BlobHandler, source: &Source, variant: &str) -> Option<Bytes> {
    let done = blobs
        .find_derived_blob(&source.hash, "thumbnail", variant)
        .await?;
    blobs.read_blob_bytes(&done.blob_hash).await.ok()
}

async fn keep(blobs: &BlobHandler, source: &Source, variant: &str, as_: Written, bytes: &Bytes) {
    if let Err(e) = blobs
        .store_derived_blob(
            &source.hash,
            "thumbnail",
            variant,
            as_.mime(),
            bytes.clone(),
        )
        .await
    {
        tracing::warn!(target: "oxicloud::inplace", error = %e, "a preview was not kept");
    }
}

/// The size of a picture as it is shown, from its start.
fn shown(start: &[u8]) -> Option<(u32, u32)> {
    let (w, h) = image::ImageReader::new(std::io::Cursor::new(start))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()
        .filter(|(w, h)| *w > 0 && *h > 0)?;
    let turned = ExifService::extract(start)
        .and_then(|e| e.orientation)
        .is_some_and(|o| (5..=8).contains(&o));
    Some(if turned { (h, w) } else { (w, h) })
}

/// The largest still upstream has of a video.
async fn still(state: &AppState, source: &Source) -> Option<Bytes> {
    let file = source.file.as_deref()?;
    for size in [
        ThumbnailSize::Large,
        ThumbnailSize::Preview,
        ThumbnailSize::Icon,
    ] {
        for format in [ThumbnailFormat::Webp, ThumbnailFormat::Jpeg] {
            let still = state
                .core
                .thumbnail_service
                .get_cached_thumbnail(
                    file,
                    Some(&source.hash),
                    size.into(),
                    format,
                    Some(&state.core.blob_handler),
                )
                .await;
            if still.is_some() {
                return still;
            }
        }
    }
    None
}

async fn start(state: &AppState, source: &Source, bytes: u64) -> Option<Vec<u8>> {
    let mut stream = state
        .core
        .blob_handler
        .read_blob_range_stream(&source.hash, 0, Some(bytes))
        .await
        .ok()?;
    let mut out = Vec::new();
    while let Some(part) = stream.try_next().await.ok()? {
        out.extend_from_slice(&part);
    }
    Some(out)
}

async fn blocking<T, R>(work: impl FnOnce() -> Option<T> + Send + 'static) -> Option<R>
where
    T: Into<R> + Send + 'static,
{
    let done = tokio::task::spawn_blocking(work).await.ok()?;
    done.map(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_with_a_preview_are_the_references() {
        for mime in [
            "image/jpeg",
            "image/png",
            "image/gif",
            "image/bmp",
            "image/webp",
            "text/plain",
            "text/markdown",
            "application/x-krita",
            "application/vnd.oasis.opendocument.text",
        ] {
            assert!(has(mime, "a", 1), "{mime}");
        }
        for mime in [
            "image/tiff",
            "image/svg+xml",
            "image/heic",
            "application/pdf",
            "audio/mpeg",
            "video/mp4",
            "text/html",
            "text/csv",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        ] {
            assert!(!has(mime, "a", 1), "{mime}");
        }
        assert!(!has("text/plain", "a", 0));
        assert!(has("application/zip", "Sketch.KRA", 1) && !has("application/zip", "a.zip", 1));
    }
}
