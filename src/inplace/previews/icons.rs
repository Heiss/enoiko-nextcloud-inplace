//! The pictures of file types (`mimeFallback`) and the few others whose
//! Nextcloud address the layer hands to clients.

use axum::extract::Path;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};

const ICONS: &str = include_str!("icons.tsv");

/// Nextcloud's name for the picture of a type.
fn of_type(mime: &str) -> &'static str {
    let is = |parts: &[&str]| parts.iter().any(|p| mime.contains(p));
    match mime {
        "application/pdf" => "application-pdf",
        "text/csv" => "x-office-spreadsheet",
        "text/calendar" => "text-calendar",
        "text/vcard" | "text/x-vcard" => "text-vcard",
        "application/internet-shortcut" => "link",
        "application/octet-stream" | "" => "file",
        "image/svg+xml" => "image",
        _ if is(&["gpx", "kml", "kmz", "geo+json"]) => "location",
        _ if is(&["spreadsheet", "excel", "numbers"]) => "x-office-spreadsheet",
        _ if is(&["presentation", "powerpoint", "keynote"]) => "x-office-presentation",
        _ if is(&["opendocument.graphics"]) => "x-office-drawing",
        _ if is(&["opendocument", "word", "pages", "visio", "onenote"]) => "x-office-document",
        _ if is(&["photoshop", "gimp", "illustrator", "postscript"]) => "image",
        _ if is(&["font"]) => "font",
        _ if is(&["epub", "ebook", "fictionbook", "rtf"]) => "text",
        _ if is(&[
            "zip",
            "tar",
            "rar-",
            "vnd.rar",
            "7z",
            "deb",
            "android.package",
        ]) =>
        {
            "package-x-generic"
        }
        _ if is(&["json", "xml", "javascript", "yaml", "php"]) => "text-code",
        "text/plain" | "text/markdown" => "text",
        m if m.starts_with("image/") => "image",
        m if m.starts_with("audio/") => "audio",
        m if m.starts_with("video/") => "video",
        m if m.starts_with("text/") => "text-code",
        _ => "application",
    }
}

/// The address of the picture of the type, on the server at `base`.
pub fn address(base: &str, mime: &str) -> String {
    format!("{base}/core/img/filetypes/{}.svg", of_type(mime))
}

/// To the picture of the type, as `mimeFallback` asks.
pub fn redirect(mime: &str) -> Response {
    let to = address(crate::common::config::server_base_path(), mime);
    (
        StatusCode::SEE_OTHER,
        [
            (header::LOCATION, to.as_str()),
            (header::CACHE_CONTROL, "private, no-cache"),
        ],
    )
        .into_response()
}

/// `/core/img/<group>/<name>.svg`
pub async fn icon(Path((group, name)): Path<(String, String)>) -> Response {
    // The instance's logo shares the address space (`theming`).
    match crate::inplace::theming::picture(&group, &name) {
        Some(logo) => picture(logo.to_owned()),
        None => answer(&format!("{group}/{name}")),
    }
}

/// `/apps/<app>/img/<name>.svg`
pub async fn of_app(Path((app, name)): Path<(String, String)>) -> Response {
    app_icon(&app, &name)
}

/// The same where the app's other addresses have a route of their own that
/// would take these (`links`).
pub fn app_icon(app: &str, name: &str) -> Response {
    answer(&format!("{app}/img/{name}"))
}

fn answer(address: &str) -> Response {
    match address.strip_suffix(".svg").and_then(draw) {
        Some(svg) => picture(svg),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn picture(svg: String) -> Response {
    (
        [
            (header::CONTENT_TYPE, "image/svg+xml"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        svg,
    )
        .into_response()
}

fn draw(name: &str) -> Option<String> {
    let mut line = ICONS
        .lines()
        .map(|l| l.split('\t'))
        .find_map(|mut l| (l.next() == Some(name)).then_some(l))?;
    let (colour, width, path) = (line.next()?, line.next()?, line.next()?);
    let left = (width.parse::<i32>().ok()? - 640) / 2;
    Some(format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"32\" height=\"32\" \
         viewBox=\"{left} -64 640 640\"><path fill=\"{colour}\" d=\"{path}\"/></svg>"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Type and name as the reference pairs them.
    #[test]
    fn types_have_the_references_pictures() {
        for (mime, name) in [
            ("image/tiff", "image"),
            ("application/x-photoshop", "image"),
            ("application/octet-stream", "file"),
            ("audio/mpeg", "audio"),
            ("video/mp4", "video"),
            ("application/pdf", "application-pdf"),
            ("text/csv", "x-office-spreadsheet"),
            (
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
                "x-office-spreadsheet",
            ),
            ("text/html", "text-code"),
            ("application/json", "text-code"),
            ("application/msword", "x-office-document"),
            (
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
                "x-office-document",
            ),
            (
                "application/vnd.oasis.opendocument.text",
                "x-office-document",
            ),
            ("application/vnd.ms-powerpoint", "x-office-presentation"),
            (
                "application/vnd.oasis.opendocument.graphics",
                "x-office-drawing",
            ),
            ("application/epub+zip", "text"),
            ("text/rtf", "text"),
            ("application/gzip", "package-x-generic"),
            ("application/x-krita", "application"),
            ("text/calendar", "text-calendar"),
            ("text/vcard", "text-vcard"),
            ("application/font-woff", "font"),
            ("application/gpx+xml", "location"),
            ("text/plain", "text"),
        ] {
            assert_eq!(of_type(mime), name, "{mime}");
            assert!(draw(&format!("filetypes/{name}")).is_some(), "{name}");
        }
    }

    /// Clients show a broken picture where the layer names one it does not
    /// draw, as it did for the activity's, the dashboard's and the
    /// notifications' icons: every address in the layer's code has one.
    #[test]
    fn every_picture_the_layer_names_is_drawn() {
        let mut dirs = vec![concat!(env!("CARGO_MANIFEST_DIR"), "/src/inplace").into()];
        let mut seen = 0;
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir::<std::path::PathBuf>(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let code = std::fs::read_to_string(&path).unwrap();
                    for (end, _) in code.match_indices(".svg") {
                        let start = code[..end]
                            .rfind(|c: char| !(c.is_ascii_alphanumeric() || "/_-".contains(c)))
                            .map_or(0, |i| i + 1);
                        let address = code[start..end].trim_start_matches('/');
                        let name = match address.split_once('/') {
                            Some(("core", rest)) => rest.strip_prefix("img/"),
                            Some(("apps", rest)) if rest.contains("/img/") => Some(rest),
                            _ => None,
                        };
                        // The logo is `theming`'s.
                        let Some(name) = name.filter(|n| *n != "logo/logo") else {
                            continue;
                        };
                        assert!(draw(name).is_some(), "{name} in {}", path.display());
                        seen += 1;
                    }
                }
            }
        }
        assert!(seen > 30, "{seen}");
    }

    #[test]
    fn only_what_is_in_the_list_is_drawn() {
        assert!(draw("actions/starred").is_some());
        assert!(draw("actions/../x").is_none());
        assert!(draw("#").is_none());
    }
}
