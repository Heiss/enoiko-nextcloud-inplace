//! Previews of plain-text and Markdown files, as Nextcloud renders them.
//!
//! Nextcloud's default preview providers include `TXT` and `MarkDown`, so it
//! answers `nc:has-preview` `true` for `text/plain` and `text/markdown`, and
//! its clients then request `/index.php/core/preview` for them. Upstream's
//! thumbnail pipeline only decodes images and answers 404, so the layer
//! renders these itself: the first lines of the file, drawn in an 8×8 bitmap
//! font (`font8x8`, no font file, no rasteriser) onto a white square, JPEG
//! like every other Nextcloud preview.
//!
//! At most [`READ_LIMIT`] bytes are read, through the `_with_perms` range
//! stream, so a huge log file costs no more than a short note. Not cached:
//! rendering is cheaper than the blob read before it.

use std::io::Cursor;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{StatusCode, header};
use axum::response::Response;
use font8x8::{BASIC_FONTS, LATIN_FONTS, UnicodeFonts};
use futures::StreamExt;
use image::{ImageFormat, Rgb, RgbImage};

use crate::application::ports::file_ports::FileRetrievalUseCase;
use crate::common::di::AppState;
use crate::domain::services::authorization::Subject;

/// Bytes read from the start of the file.
pub const READ_LIMIT: u64 = 16 * 1024;

const PAPER: Rgb<u8> = Rgb([255, 255, 255]);
const INK: Rgb<u8> = Rgb([40, 40, 40]);

/// Whether Nextcloud renders a preview for this type beyond images.
pub fn handles(mime: &str) -> bool {
    matches!(mime, "text/plain" | "text/markdown" | "text/x-markdown")
}

fn glyph(c: char) -> [u8; 8] {
    BASIC_FONTS
        .get(c)
        .or_else(|| LATIN_FONTS.get(c))
        .or_else(|| BASIC_FONTS.get('?'))
        .unwrap_or([0; 8])
}

/// Draw `text` onto a `side`×`side` square.
pub fn render(text: &str, side: u32) -> RgbImage {
    let side = side.max(16);
    // About 20 columns at any size, never below the font's native 8 px:
    // a preview tile is seen small, so legible beats complete.
    let scale = (side / 160).max(1);
    let cell = 8 * scale;
    let margin = cell;
    let cols = ((side - 2 * margin) / cell).max(1) as usize;
    let rows = ((side - 2 * margin) / (cell + scale)).max(1) as usize;
    let mut img = RgbImage::from_pixel(side, side, PAPER);

    let lines = text
        .lines()
        .flat_map(|l| {
            let chars: Vec<char> = l
                .chars()
                .map(|c| if c == '\t' { ' ' } else { c })
                .filter(|c| !c.is_control())
                .collect();
            if chars.is_empty() {
                vec![Vec::new()]
            } else {
                chars.chunks(cols).map(<[char]>::to_vec).collect()
            }
        })
        .take(rows);
    for (row, line) in lines.enumerate() {
        let y0 = margin + row as u32 * (cell + scale);
        for (col, c) in line.into_iter().enumerate() {
            let x0 = margin + col as u32 * cell;
            for (gy, bits) in glyph(c).iter().enumerate() {
                for gx in 0..8 {
                    if bits & (1 << gx) == 0 {
                        continue;
                    }
                    for dy in 0..scale {
                        for dx in 0..scale {
                            img.put_pixel(x0 + gx * scale + dx, y0 + gy as u32 * scale + dy, INK);
                        }
                    }
                }
            }
        }
    }
    img
}

/// Render the preview of `file_id` for `user_id`; `None` when the content
/// cannot be read (the caller answers 404, as for any missing preview).
pub async fn respond(
    state: &Arc<AppState>,
    file_id: &str,
    user_id: uuid::Uuid,
    side: u32,
    etag: String,
) -> Option<Response> {
    let mut stream = Box::into_pin(
        state
            .applications
            .file_retrieval_service
            .get_file_range_stream_with_perms(
                file_id,
                Subject::User(user_id),
                0,
                Some(READ_LIMIT - 1),
            )
            .await
            .ok()?,
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        bytes.extend_from_slice(&chunk.ok()?);
        if bytes.len() as u64 >= READ_LIMIT {
            bytes.truncate(READ_LIMIT as usize);
            break;
        }
    }
    let text = String::from_utf8_lossy(&bytes);
    let img = render(&text, side);
    let mut jpeg = Cursor::new(Vec::new());
    img.write_to(&mut jpeg, ImageFormat::Jpeg).ok()?;
    let jpeg = jpeg.into_inner();
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "image/jpeg")
        .header(header::CONTENT_LENGTH, jpeg.len())
        .header(
            header::CACHE_CONTROL,
            crate::interfaces::api::handlers::file_handler::FileHandler::THUMBNAIL_CACHE_CONTROL,
        )
        .header(header::ETAG, etag)
        .body(Body::from(jpeg))
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inked(img: &RgbImage) -> usize {
        img.pixels().filter(|p| **p == INK).count()
    }

    #[test]
    fn text_types_match_nextclouds_default_providers() {
        assert!(handles("text/plain") && handles("text/markdown"));
        assert!(!handles("text/html") && !handles("image/png"));
    }

    #[test]
    fn renders_ink_for_text_and_none_for_blank() {
        let img = render("Hallo Grüße\n# Titel", 150);
        assert_eq!(img.dimensions(), (150, 150));
        assert!(inked(&img) > 0);
        assert_eq!(inked(&render(" \n\t\n", 400)), 0);
    }

    #[test]
    fn long_input_stays_inside_the_square() {
        // put_pixel panics out of bounds, so this pins the wrapping maths.
        let long = "x".repeat(5000) + &"\n".repeat(500);
        for side in [16, 150, 400, 800] {
            render(&long, side);
        }
    }
}
