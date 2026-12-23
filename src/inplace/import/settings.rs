//! What an account set for itself in Nextcloud: its picture, its language,
//! and the settings of apps Enoiko has.
//!
//! What stays behind, and why: decision `inplace/docs/decisions/importer-leaves-behind.md`.

use std::io::Cursor;

use base64::Engine;
use image::{DynamicImage, ImageFormat, imageops::FilterType};
use serde_json::{Value, json};
use uuid::Uuid;

use super::report::Report;
use super::source::Source;
use super::target::Target;
use crate::infrastructure::services::image_decode::decode_bounded;
use crate::inplace::{language, notes, paperless};

/// Enoiko's limit for a picture, as the `data:` URI it stores.
const MAX_PICTURE: usize = 512 * 1024;

pub async fn import(
    src: &Source,
    dst: &Target,
    uid: &str,
    user: Uuid,
    rep: &mut Report,
) -> Result<(), String> {
    let db = |e: sqlx::Error| format!("Enoiko database: {e}");

    if let Some(code) = src.preference(uid, "core", "lang").await? {
        language::adopt(&dst.pool, user, &code).await.map_err(db)?;
    }

    // Nextcloud hides them unless told otherwise, Enoiko shows them.
    let shown = src.preference(uid, "files", "show_hidden").await?;
    dst.users
        .update_ui_preferences(
            user,
            &json!({ "hide_dotfiles": shown.as_deref() != Some("1") }),
        )
        .await
        .map_err(|e| format!("web interface settings: {e}"))?;

    if let Some(stored) = src.preference(uid, "notes", "settings").await? {
        let whole = match serde_json::from_str::<Value>(&stored) {
            Ok(v) => notes::adopt_settings(&dst.pool, user, &v)
                .await
                .map_err(db)?,
            Err(_) => false,
        };
        if !whole {
            rep.note(
                "some settings of the Notes app are not valid in Enoiko; check the notes folder",
            );
        }
    }

    let paper = |key| src.preference(uid, "integration_paperless", key);
    if let (Some(url), Some(token)) = (paper("url").await?, paper("token").await?) {
        paperless::store(&dst.pool, user, &url, &token)
            .await
            .map_err(db)?;
        if !paperless::may_reach(&url) {
            rep.note(
                "Paperless is on the server's own network; the server needs \
                 ENOIKO_NEXTCLOUD_ALLOW_LOCAL_REMOTE_SERVERS=true to send there",
            );
        }
    }

    picture(src, dst, uid, user, rep).await
}

/// The picture the person chose. The one Nextcloud draws from the name is not
/// worth keeping: Enoiko draws its own.
async fn picture(
    src: &Source,
    dst: &Target,
    uid: &str,
    user: Uuid,
    rep: &mut Report,
) -> Result<(), String> {
    if src
        .preference(uid, "avatar", "generated")
        .await?
        .is_some_and(|v| v == "true")
    {
        return Ok(());
    }
    for ext in ["png", "jpg"] {
        let content = match src.app_data(&format!("avatar/{uid}/avatar.{ext}")).await {
            Ok(None) => continue,
            Ok(Some(c)) => c,
            Err(e) => {
                rep.note(format!("the picture of the account did not come over: {e}"));
                return Ok(());
            }
        };
        match data_uri(&content) {
            Some(uri) => {
                dst.users
                    .update_image(user, Some(uri))
                    .await
                    .map_err(|e| format!("the picture of the account: {e}"))?;
                rep.picture = true;
            }
            None => rep.note("the picture of the account cannot be read; not taken over"),
        }
        return Ok(());
    }
    Ok(())
}

/// A picture as Enoiko stores it, made smaller if it is too large.
fn data_uri(content: &[u8]) -> Option<String> {
    let uri = |mime: &str, bytes: &[u8]| {
        let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
        let uri = format!("data:{mime};base64,{b64}");
        (uri.len() <= MAX_PICTURE).then_some(uri)
    };
    let picture = decode_bounded(content).ok()?;
    let mime = match image::guess_format(content).ok()? {
        ImageFormat::Png => Some("image/png"),
        ImageFormat::Jpeg => Some("image/jpeg"),
        _ => None,
    };
    if let Some(uri) = mime.and_then(|m| uri(m, content)) {
        return Some(uri);
    }
    // The largest size clients ask for is 512.
    [512, 256].into_iter().find_map(|side| {
        let small = picture.resize(side, side, FilterType::Lanczos3);
        let (mime, format, small) = if small.color().has_alpha() {
            ("image/png", ImageFormat::Png, small)
        } else {
            let rgb = DynamicImage::ImageRgb8(small.into_rgb8());
            ("image/jpeg", ImageFormat::Jpeg, rgb)
        };
        let mut out = Vec::new();
        small.write_to(&mut Cursor::new(&mut out), format).ok()?;
        uri(mime, &out)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(side: u32, alpha: bool) -> Vec<u8> {
        let mut x = 1u32;
        let mut next = || {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (x >> 24) as u8
        };
        let picture = image::RgbaImage::from_fn(side, side, |_, _| {
            image::Rgba([next(), next(), next(), if alpha { next() } else { 255 }])
        });
        let mut picture = DynamicImage::ImageRgba8(picture);
        if !alpha {
            picture = DynamicImage::ImageRgb8(picture.into_rgb8());
        }
        let mut out = Vec::new();
        picture
            .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
            .unwrap();
        out
    }

    #[test]
    fn a_picture_is_kept_as_it_is_or_made_to_fit() {
        let b64 = |c: &[u8]| base64::engine::general_purpose::STANDARD.encode(c);
        let small = noise(64, false);
        assert_eq!(
            data_uri(&small).unwrap(),
            format!("data:image/png;base64,{}", b64(&small))
        );
        // Incompressible, so both are far over the limit as they come.
        let large = data_uri(&noise(1024, false)).unwrap();
        assert!(large.starts_with("data:image/jpeg;base64,") && large.len() <= MAX_PICTURE);
        let clear = data_uri(&noise(1024, true)).unwrap();
        assert!(clear.starts_with("data:image/png;base64,") && clear.len() <= MAX_PICTURE);
        assert!(data_uri(b"no picture").is_none());
    }
}
