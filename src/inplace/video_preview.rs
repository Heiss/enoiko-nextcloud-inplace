//! Previews of videos on `/index.php/core/preview`.
//!
//! Upstream has a still of a video when the server has ffmpeg, or when the
//! browser that uploaded it sent one, but shows it to its own web client
//! only. Nextcloud's clients ask for JPEG, and upstream keeps its own stills
//! as WebP. Nothing is made here: a video without a still answers 404, like
//! a Nextcloud without ffmpeg.

use std::io::Cursor;
use std::path::Path;

use axum::body::Body;
use axum::http::{StatusCode, header};
use axum::response::Response;
use image::ImageFormat;

use crate::application::ports::thumbnail_ports::{ThumbnailFormat, ThumbnailSize};
use crate::common::di::AppState;
use crate::interfaces::api::handlers::file_handler::FileHandler;

pub fn handles(mime: &str) -> bool {
    mime.starts_with("video/")
}

/// The still of a file the caller may read, in the size asked for or the
/// next one there is.
pub async fn respond(
    state: &AppState,
    file_id: &str,
    blob_hash: &str,
    size: ThumbnailSize,
    etag: String,
) -> Option<Response> {
    let sizes = [
        size,
        ThumbnailSize::Preview,
        ThumbnailSize::Large,
        ThumbnailSize::Icon,
    ];
    for size in sizes {
        for format in [ThumbnailFormat::Jpeg, ThumbnailFormat::Webp] {
            let still = state
                .core
                .thumbnail_service
                .get_cached_thumbnail(
                    file_id,
                    Some(blob_hash),
                    size.into(),
                    format,
                    Some(&state.core.blob_handler),
                )
                .await;
            let Some(still) = still else { continue };
            let jpeg = tokio::task::spawn_blocking(move || as_jpeg(&still))
                .await
                .ok()??;
            return Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "image/jpeg")
                .header(header::CONTENT_LENGTH, jpeg.len())
                .header(header::CACHE_CONTROL, FileHandler::THUMBNAIL_CACHE_CONTROL)
                .header(header::ETAG, etag)
                .body(Body::from(jpeg))
                .ok();
        }
    }
    None
}

/// Where upstream puts a video for ffmpeg to read: on the data volume, next
/// to the folder `.thumbnails` rather than in it, because upstream stopped
/// creating that and no new installation had a still of any video.
pub fn temp_dir(thumbnails_root: &Path) -> &Path {
    thumbnails_root.parent().unwrap_or(thumbnails_root)
}

fn as_jpeg(still: &[u8]) -> Option<Vec<u8>> {
    if still.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some(still.to_vec());
    }
    let mut out = Cursor::new(Vec::new());
    image::load_from_memory(still)
        .ok()?
        .to_rgb8()
        .write_to(&mut out, ImageFormat::Jpeg)
        .ok()?;
    Some(out.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression: the folder for the temporary copy did not exist, so
    /// ffmpeg never saw a video.
    #[test]
    fn the_folder_for_the_copy_exists_without_old_thumbnails() {
        let storage = tempfile::tempdir().unwrap();
        let dir = temp_dir(&storage.path().join(".thumbnails")).to_owned();
        assert!(tempfile::Builder::new().tempfile_in(dir).is_ok());
    }

    #[test]
    fn upstreams_webp_becomes_jpeg() {
        let mut webp = Cursor::new(Vec::new());
        image::RgbImage::new(4, 2)
            .write_to(&mut webp, ImageFormat::WebP)
            .unwrap();
        let jpeg = as_jpeg(webp.get_ref()).unwrap();
        let still = image::load_from_memory_with_format(&jpeg, ImageFormat::Jpeg).unwrap();
        assert_eq!((still.width(), still.height()), (4, 2));
        assert!(as_jpeg(b"no picture").is_none());
    }
}
