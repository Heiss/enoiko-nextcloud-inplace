//! From a picture to its preview: cut, scaled and written in the type
//! Nextcloud answers (PNG, GIF and WebP stay what they are, everything
//! without transparency worth keeping is a JPEG).

use std::io::{Cursor, Read};

use fast_image_resize::images::{Image, ImageRef};
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
use image::codecs::gif::GifEncoder;
use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, ImageFormat, RgbImage, RgbaImage};

/// As upstream's thumbnails.
const JPEG_QUALITY: u8 = 80;
const WEBP_QUALITY: f32 = 82.0;
/// The largest picture taken out of a document.
const INSIDE_LIMIT: u64 = 32 << 20;

/// What a preview is written as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Written {
    Jpeg,
    Png,
    Gif,
    WebP,
}

impl Written {
    pub fn mime(self) -> &'static str {
        match self {
            Self::Jpeg => "image/jpeg",
            Self::Png => "image/png",
            Self::Gif => "image/gif",
            Self::WebP => "image/webp",
        }
    }

    pub fn ext(self) -> &'static str {
        match self {
            Self::Jpeg => "jpg",
            Self::Png => "png",
            Self::Gif => "gif",
            Self::WebP => "webp",
        }
    }
}

/// `picture` in exactly this size: its middle, where the shape differs.
pub fn preview(picture: DynamicImage, size: (u32, u32), as_: Written) -> Option<Vec<u8>> {
    let picture = scaled(picture, size, as_ != Written::Jpeg)?;
    let mut out = Cursor::new(Vec::new());
    match as_ {
        Written::Jpeg => picture
            .into_rgb8()
            .write_with_encoder(JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY))
            .ok()?,
        Written::Png => picture.write_to(&mut out, ImageFormat::Png).ok()?,
        Written::Gif => {
            let (w, h) = (picture.width(), picture.height());
            GifEncoder::new_with_speed(&mut out, 10)
                .encode(&picture.into_rgba8(), w, h, image::ExtendedColorType::Rgba8)
                .ok()?;
        }
        Written::WebP => {
            let rgba = picture.into_rgba8();
            let bytes = webp::Encoder::from_rgba(&rgba, rgba.width(), rgba.height())
                .encode(WEBP_QUALITY)
                .to_vec();
            out = Cursor::new(bytes);
        }
    }
    Some(out.into_inner())
}

fn scaled(picture: DynamicImage, (w, h): (u32, u32), alpha: bool) -> Option<DynamicImage> {
    let (sw, sh) = (picture.width(), picture.height());
    let alpha = alpha && picture.color().has_alpha();
    if (sw, sh) == (w, h) {
        return Some(picture);
    }
    let (pixels, kind) = if alpha {
        (picture.into_rgba8().into_raw(), PixelType::U8x4)
    } else {
        (picture.into_rgb8().into_raw(), PixelType::U8x3)
    };
    let from = ImageRef::new(sw, sh, &pixels, kind).ok()?;
    let mut to = Image::new(w, h, kind);
    let options = ResizeOptions::new()
        .resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3))
        .fit_into_destination(Some((0.5, 0.5)));
    Resizer::new().resize(&from, &mut to, &options).ok()?;
    let to = to.into_vec();
    if alpha {
        RgbaImage::from_raw(w, h, to).map(DynamicImage::ImageRgba8)
    } else {
        RgbImage::from_raw(w, h, to).map(DynamicImage::ImageRgb8)
    }
}

/// The picture a document carries of itself (`entry` of the ZIP file).
pub fn inside(document: &[u8], entry: &str) -> Option<Vec<u8>> {
    let mut zip = zip::ZipArchive::new(Cursor::new(document)).ok()?;
    let mut out = Vec::new();
    zip.by_name(entry)
        .ok()?
        .take(INSIDE_LIMIT + 1)
        .read_to_end(&mut out)
        .ok()?;
    (out.len() as u64 <= INSIDE_LIMIT).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, Rgba};
    use std::io::Write;

    /// Red, green and blue thirds.
    fn striped() -> DynamicImage {
        DynamicImage::ImageRgb8(RgbImage::from_fn(300, 100, |x, _| match x {
            0..100 => Rgb([255, 0, 0]),
            100..200 => Rgb([0, 255, 0]),
            _ => Rgb([0, 0, 255]),
        }))
    }

    #[test]
    fn a_cut_is_the_middle_in_every_type() {
        for as_ in [Written::Jpeg, Written::Png, Written::Gif, Written::WebP] {
            let bytes = preview(striped(), (40, 40), as_).unwrap();
            let format = image::guess_format(&bytes).unwrap();
            assert_eq!(format.to_mime_type(), as_.mime());
            let small = image::load_from_memory(&bytes).unwrap().into_rgb8();
            assert_eq!(small.dimensions(), (40, 40));
            for at in [(4, 20), (20, 20), (35, 20)] {
                let [r, g, b] = small.get_pixel(at.0, at.1).0;
                assert!(r < 60 && g > 190 && b < 60, "{as_:?} {at:?} {r} {g} {b}");
            }
        }
    }

    #[test]
    fn what_shines_through_stays_so_but_not_in_jpeg() {
        let clear = DynamicImage::ImageRgba8(RgbaImage::from_pixel(30, 30, Rgba([9, 9, 9, 0])));
        let png = preview(clear.clone(), (10, 10), Written::Png).unwrap();
        let png = image::load_from_memory(&png).unwrap().into_rgba8();
        assert_eq!(png.get_pixel(5, 5).0[3], 0);
        assert!(preview(clear, (10, 10), Written::Jpeg).is_some());
    }

    #[test]
    fn a_very_small_picture_can_be_cut() {
        let dot = DynamicImage::ImageRgb8(RgbImage::new(3, 1));
        assert!(preview(dot, (1, 1), Written::Png).is_some());
    }

    #[test]
    fn a_document_shows_its_own_picture() {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file(
            "Thumbnails/thumbnail.png",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(b"picture").unwrap();
        let file = zip.finish().unwrap().into_inner();
        assert_eq!(
            inside(&file, "Thumbnails/thumbnail.png").as_deref(),
            Some(&b"picture"[..])
        );
        assert!(inside(&file, "preview.png").is_none());
        assert!(inside(b"no zip", "preview.png").is_none());
    }
}
