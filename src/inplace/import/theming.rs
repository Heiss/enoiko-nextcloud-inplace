//! The instance's name, addresses, colours, logo and background (decision
//! `inplace/docs/decisions/nc-theming.md`): the apps show them.

use super::source::Source;
use super::target::Target;
use crate::inplace::theming::{self, Kind, MAX_IMAGE, ThemingDto, image_type};

/// Nextcloud's names for the settings, which `ThemingDto::set` knows.
const KEYS: [&str; 7] = [
    "name",
    "slogan",
    "url",
    "imprintUrl",
    "privacyUrl",
    "primary_color",
    "background_color",
];

/// Take them over, once: what an administrator set in Enoiko since, a reset
/// to the default included, stays. Returns what did not come over, or `None`
/// if there was nothing to do.
pub async fn import(src: &Source, dst: &Target) -> Result<Option<Vec<String>>, String> {
    let db = |e: sqlx::Error| format!("Enoiko database: {e}");
    if theming::ever_set(&dst.pool).await.map_err(db)? {
        return Ok(None);
    }
    let mut notes = Vec::new();
    let mut settings = ThemingDto::default();
    for key in KEYS {
        if let Some(value) = src.app_config("theming", key).await? {
            match with(&settings, key, value) {
                Ok(s) => settings = s,
                Err(why) => notes.push(format!("`{key}` of the theming: {why}")),
            }
        }
    }
    let mut pictures = Vec::new();
    for (kind, mime_key) in [
        (Kind::Logo, "logoMime"),
        (Kind::Background, "backgroundMime"),
    ] {
        // Also set, but no type, where a plain colour replaces the picture.
        let mime = src.app_config("theming", mime_key).await?;
        if !mime.is_some_and(|m| m.starts_with("image/")) {
            continue;
        }
        let name = kind.name();
        match src
            .app_data(&format!("theming/global/images/{name}"))
            .await
            .and_then(|data| usable(data.ok_or("the file is missing")?))
        {
            Ok((mime, data)) => pictures.push((kind, mime, data)),
            Err(why) => notes.push(format!("the {name} of the theming: {why}")),
        }
    }
    if settings == ThemingDto::default() && pictures.is_empty() {
        return Ok((!notes.is_empty()).then_some(notes));
    }
    // All or nothing: a second run finds the theming set and leaves it alone.
    let mut tx = dst.pool.begin().await.map_err(db)?;
    for (kind, mime, data) in &pictures {
        theming::put_image(&mut tx, *kind, Some((mime, data)))
            .await
            .map_err(db)?;
    }
    theming::put_settings(&mut tx, &settings)
        .await
        .map_err(db)?;
    tx.commit().await.map_err(db)?;
    Ok(Some(notes))
}

/// `settings` with one more value, if Enoiko takes it.
fn with(settings: &ThemingDto, key: &str, value: String) -> Result<ThemingDto, &'static str> {
    let mut s = settings.clone();
    s.set(key, value);
    s.checked()
}

fn usable(data: Vec<u8>) -> Result<(&'static str, Vec<u8>), String> {
    if data.len() > MAX_IMAGE {
        return Err("the picture is larger than 5 MB".into());
    }
    let mime = image_type(&data).ok_or("not a picture Enoiko shows")?;
    Ok((mime, data))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One value Enoiko refuses must not cost the others.
    #[test]
    fn a_refused_value_leaves_the_others() {
        let s = with(&ThemingDto::default(), "name", "My <b>Cloud</b>".into()).unwrap();
        assert!(with(&s, "url", "not an address".into()).is_err());
        let s = with(&s, "primary_color", "#FF8800".into()).unwrap();
        assert_eq!(
            (&*s.name, &*s.url, &*s.primary_color),
            ("My Cloud", "", "#ff8800")
        );
    }

    #[test]
    fn only_pictures_of_a_size_enoiko_takes() {
        assert_eq!(usable(b"<svg/>".to_vec()).unwrap().0, "image/svg+xml");
        assert!(usable(b"<html>".to_vec()).is_err());
        let mut large = b"\x89PNG".to_vec();
        large.resize(MAX_IMAGE + 1, 0);
        assert!(usable(large).is_err());
    }
}
