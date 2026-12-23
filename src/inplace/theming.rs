//! The logo the apps show (decision `nc-theming-logo.md`).
//!
//! Upstream's capabilities name `<base>/logo.png` as `theming.logo` and
//! `logoheader`, a file Enoiko does not ship, so the Android and iOS apps
//! showed no logo in the account header. The reference names
//! `/core/img/logo/logo.svg?v=0`, the address this layer answers with
//! Enoiko's own logo (not Nextcloud's artwork).

/// Where the reference serves its logo, the query included.
const LOGO: &str = "/core/img/logo/logo.svg";
const LOGO_QUERY: &str = "?v=0";
/// What upstream's capabilities name.
const UPSTREAM_LOGO: &str = "/logo.png";

/// A copy of `frontend/static/logo/logo-plain.svg`: the image's Rust build
/// stages copy `src/` only, so the file the web build serves is out of reach.
static SVG: &str = include_str!("logo.svg");

/// The picture behind `/core/img/{group}/{name}`, when it is the logo.
pub fn picture(group: &str, name: &str) -> Option<&'static str> {
    (group == "logo" && name == "logo.svg").then_some(SVG)
}

/// Point upstream's logo URL at the one this layer serves.
pub fn logo_url(upstream: &str) -> Option<String> {
    let base = upstream.strip_suffix(UPSTREAM_LOGO)?;
    Some(format!("{base}{LOGO}{LOGO_QUERY}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upstream_logo_points_at_the_served_one() {
        assert_eq!(
            logo_url("https://cloud.example/logo.png").as_deref(),
            Some("https://cloud.example/core/img/logo/logo.svg?v=0")
        );
        assert_eq!(logo_url("https://cloud.example/custom.svg"), None);
    }

    #[test]
    fn only_the_logo_is_served() {
        assert!(picture("logo", "logo.svg").is_some_and(|s| s.starts_with("<svg")));
        assert!(picture("filetypes", "logo.svg").is_none());
    }
}
