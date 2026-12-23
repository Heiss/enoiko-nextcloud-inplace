//! Previews of plain-text and Markdown files, as Nextcloud renders them.
//!
//! Nextcloud's default preview providers include `TXT` and `MarkDown`, so it
//! answers `nc:has-preview` `true` for `text/plain` and `text/markdown`, and
//! its clients then request `/index.php/core/preview` for them. Upstream's
//! thumbnail pipeline only decodes images and answers 404, so the layer
//! renders these itself: the first lines of the file, drawn in an 8×8 bitmap
//! font (`font8x8`, no font file, no rasteriser) onto a white square.
//!
//! `inplace::previews` reads the first [`READ_LIMIT`] bytes, so a huge log
//! file costs no more than a short note, and keeps nothing: drawing is
//! cheaper than the read before it.

use font8x8::{BASIC_FONTS, LATIN_FONTS, UnicodeFonts};
use image::{Rgb, RgbImage};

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
