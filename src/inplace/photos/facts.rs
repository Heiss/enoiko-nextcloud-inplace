//! How large a photo is, measured from the picture itself.
//!
//! Upstream reads the size from the EXIF data. Most pictures without a
//! camera behind them have none, and an edited one often still has the size
//! it had before. Nextcloud measures (`nc:metadata-photos-size`), so the
//! layer does, once per content: a trigger on `storage.files` puts new
//! content into `inplace.nc_photo_sizes`, and [`run`] reads as much of its
//! start as it takes. Decision `inplace/docs/decisions/nc-photo-facts.md`.

use std::io::Cursor;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::{StreamExt, TryStreamExt};
use image::{ImageFormat, ImageReader};
use sqlx::PgPool;

use crate::common::di::AppState;
use crate::infrastructure::services::blob_handler::BlobHandler;

/// SQL for a photo's `created_at`, `width`, `height` and `preview`, from
/// [`JOINS`]. A video's date is its modification time, as on Nextcloud. The
/// size of a HEIC photo is what it says itself.
pub const COLUMNS: &str = "
    CASE WHEN f.mime_type NOT LIKE 'video/%' THEN m.created_at END AS created_at,
    COALESCE(z.width, CASE WHEN f.mime_type = 'image/heic' THEN m.width END) AS width,
    COALESCE(z.height, CASE WHEN f.mime_type = 'image/heic' THEN m.height END) AS height,
    f.mime_type LIKE 'video/%' AND (
        EXISTS (SELECT 1 FROM storage.file_attached_blobs a
                 WHERE a.file_id = f.id AND a.kind = 'preview')
        OR EXISTS (SELECT 1 FROM storage.content_derived_blobs d
                    WHERE d.source_hash = f.blob_hash AND d.kind = 'thumbnail'
                      AND d.blob_hash IS NOT NULL)) AS preview";

/// What [`COLUMNS`] needs beside `storage.files f`.
pub const JOINS: &str = "
    LEFT JOIN storage.content_metadata m ON m.source_hash = f.blob_hash
    LEFT JOIN inplace.nc_photo_sizes z ON z.source_hash = f.blob_hash";

/// The types Nextcloud has an `original_date_time` for.
pub fn is_dated(mime: &str) -> bool {
    matches!(
        mime,
        "image/jpeg"
            | "image/jpg"
            | "image/png"
            | "image/webp"
            | "image/heic"
            | "video/mp4"
            | "video/quicktime"
    )
}

const TICK: Duration = Duration::from_secs(2);
const SWEEP: Duration = Duration::from_secs(24 * 3600);
const BATCH: i64 = 64;
const AT_ONCE: usize = 4;
/// Content that cannot be read is tried again after 1, 2, 4, … minutes.
const TRIES: i16 = 8;
/// How much of a file is read, one after the other, until its size is found.
const STARTS: [u64; 3] = [64 << 10, 1 << 20, 16 << 20];

/// Measure what is due, forever.
pub async fn run(state: Arc<AppState>, pool: Arc<PgPool>) {
    let mut swept: Option<Instant> = None;
    loop {
        match measure_due(&state.core.blob_handler, &pool).await {
            // Look again at once until nothing is due.
            Ok(n) if n > 0 => continue,
            Ok(_) => {}
            Err(e) => {
                tracing::warn!(target: "oxicloud::inplace", error = %e, "photos not measured");
            }
        }
        if swept.is_none_or(|at| at.elapsed() >= SWEEP) {
            swept = Some(Instant::now());
            if let Err(e) = sweep(&pool).await {
                tracing::warn!(target: "oxicloud::inplace", error = %e, "photo sizes not swept");
            }
        }
        tokio::time::sleep(TICK).await;
    }
}

async fn sweep(pool: &PgPool) -> sqlx::Result<()> {
    sqlx::query(
        "DELETE FROM inplace.nc_photo_sizes z
          WHERE NOT EXISTS (SELECT 1 FROM storage.files f WHERE f.blob_hash = z.source_hash)",
    )
    .execute(pool)
    .await?;
    Ok(())
}

async fn measure_due(blobs: &BlobHandler, pool: &PgPool) -> sqlx::Result<usize> {
    let due: Vec<String> = sqlx::query_scalar(
        "SELECT source_hash::text FROM inplace.nc_photo_sizes
          WHERE due_at <= now() ORDER BY due_at LIMIT $1",
    )
    .bind(BATCH)
    .fetch_all(pool)
    .await?;
    futures::stream::iter(&due)
        .map(Ok)
        .try_for_each_concurrent(AT_ONCE, |hash| async move {
            match measure(blobs, hash).await {
                Ok(size) => {
                    sqlx::query(
                        "UPDATE inplace.nc_photo_sizes
                            SET width = $2, height = $3, due_at = NULL WHERE source_hash = $1",
                    )
                    .bind(hash)
                    .bind(size.map(|s| s.0))
                    .bind(size.map(|s| s.1))
                    .execute(pool)
                    .await
                }
                Err(e) => {
                    tracing::debug!(target: "oxicloud::inplace", hash, "photo not measured: {e}");
                    sqlx::query(
                        "UPDATE inplace.nc_photo_sizes
                            SET tries = tries + 1,
                                due_at = CASE WHEN tries + 1 < $2
                                    THEN now() + interval '1 minute' * power(2, tries) END
                          WHERE source_hash = $1",
                    )
                    .bind(hash)
                    .bind(TRIES)
                    .execute(pool)
                    .await
                }
            }
            .map(|_| ())
        })
        .await?;
    Ok(due.len())
}

/// `None`: this is no picture whose size can be told.
async fn measure(blobs: &BlobHandler, hash: &str) -> Result<Option<(i32, i32)>, String> {
    for wanted in STARTS {
        let mut stream = blobs
            .read_blob_range_stream(hash, 0, Some(wanted))
            .await
            .map_err(|e| e.to_string())?;
        let mut start = Vec::new();
        while let Some(part) = stream.try_next().await.map_err(|e| e.to_string())? {
            start.extend_from_slice(&part);
        }
        if let Some(size) = size_of(&start) {
            return Ok(Some(size));
        }
        if (start.len() as u64) < wanted {
            break;
        }
    }
    Ok(None)
}

/// The size of the picture that starts with these bytes, as it is shown.
fn size_of(start: &[u8]) -> Option<(i32, i32)> {
    let reader = ImageReader::new(Cursor::new(start))
        .with_guessed_format()
        .ok()?;
    let format = reader.format()?;
    if !matches!(
        format,
        ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::WebP
    ) {
        return None;
    }
    let (width, height) = reader.into_dimensions().ok()?;
    let size = (i32::try_from(width).ok()?, i32::try_from(height).ok()?);
    Some(if format == ImageFormat::Jpeg && lies_on_its_side(start) {
        (size.1, size.0)
    } else {
        size
    })
}

/// Whether the EXIF data tell to turn the picture by a quarter. Nextcloud
/// only knows the orientation of a photo that also has a part about the shot.
fn lies_on_its_side(jpeg: &[u8]) -> bool {
    let Ok(exif) = exif::Reader::new().read_from_container(&mut Cursor::new(jpeg)) else {
        return false;
    };
    exif.fields()
        .any(|f| f.tag.context() == exif::Context::Exif)
        && exif
            .get_field(exif::Tag::Orientation, exif::In::PRIMARY)
            .and_then(|f| f.value.get_uint(0))
            .is_some_and(|o| o >= 5)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{DynamicImage, RgbImage};

    fn picture(format: ImageFormat) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        DynamicImage::ImageRgb8(RgbImage::from_fn(300, 200, |x, y| {
            image::Rgb([(x * 7) as u8, (y * 11) as u8, (x * y) as u8])
        }))
        .write_to(&mut out, format)
        .unwrap();
        out.into_inner()
    }

    /// EXIF with this orientation, and with `shot` the size a camera noted.
    fn with_exif(jpeg: &[u8], orientation: u8, shot: bool) -> Vec<u8> {
        let mut tiff = b"MM\0*\0\0\0\x08".to_vec();
        tiff.extend([0, 1 + u8::from(shot)]);
        tiff.extend([1, 0x12, 0, 3, 0, 0, 0, 1, 0, orientation, 0, 0]);
        if shot {
            tiff.extend([0x87, 0x69, 0, 4, 0, 0, 0, 1, 0, 0, 0, 38]);
        }
        tiff.extend([0; 4]);
        if shot {
            tiff.extend([0, 1, 0xA0, 0x02, 0, 4, 0, 0, 0, 1, 0, 0, 0x0F, 0xA0]);
            tiff.extend([0; 4]);
        }
        let mut out = jpeg[..2].to_vec();
        out.extend([0xFF, 0xE1]);
        out.extend(((tiff.len() + 8) as u16).to_be_bytes());
        out.extend(b"Exif\0\0");
        out.extend(tiff);
        out.extend(&jpeg[2..]);
        out
    }

    #[test]
    fn the_picture_is_measured_from_its_start() {
        for format in [ImageFormat::Jpeg, ImageFormat::Png, ImageFormat::WebP] {
            let bytes = picture(format);
            assert_eq!(size_of(&bytes), Some((300, 200)), "{format:?}");
            assert_eq!(
                size_of(&bytes[..bytes.len() / 2]),
                Some((300, 200)),
                "the first half of a {format:?}"
            );
        }
        assert_eq!(size_of(b"hello world"), None);
        assert_eq!(size_of(b""), None);
        assert_eq!(size_of(b"GIF89a\x2c\x01\xc8\0\0\0\0"), None);
    }

    /// Regression: the size a camera noted was answered for a picture that
    /// had been scaled since, and one on its side was not turned.
    #[test]
    fn what_exif_says_only_turns_it() {
        let jpeg = picture(ImageFormat::Jpeg);
        for (orientation, shot, size) in [
            (1, true, (300, 200)),
            (3, true, (300, 200)),
            (6, true, (200, 300)),
            (8, true, (200, 300)),
            (6, false, (300, 200)),
        ] {
            assert_eq!(
                size_of(&with_exif(&jpeg, orientation, shot)),
                Some(size),
                "orientation {orientation}, shot {shot}"
            );
        }
    }
}
