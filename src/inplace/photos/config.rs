//! Settings, all `ENOIKO_PHOTO_ML…` environment variables.

use std::path::PathBuf;

use crate::common::config::AppConfig;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Models run in this process.
    Builtin,
    /// Another process runs them, reached over HTTP.
    Worker,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TagLanguage {
    German,
    English,
    /// Photos are searchable but get no tags.
    Off,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub mode: Mode,
    pub models_dir: PathBuf,
    pub worker_url: Option<String>,
    pub worker_token: Option<String>,
    /// Photos analysed at the same time.
    pub parallel: usize,
    pub tags: TagLanguage,
    /// Whether faces are looked for: upstream's own switch,
    /// `OXICLOUD_ENABLE_FACES`, off unless the operator sets it.
    pub faces: bool,
}

impl Config {
    pub fn from_env(app: &AppConfig) -> Self {
        Self::read(app, |name| std::env::var(name).ok())
    }

    fn read(app: &AppConfig, var: impl Fn(&str) -> Option<String>) -> Self {
        let var = |name: &str| {
            var(name)
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        let choice = |name: &str| var(name).map(|v| v.to_lowercase());
        let unknown = |name: &str, value: &str| {
            tracing::warn!(target: "oxicloud::photos", "{name}={value} is not a known value");
        };
        let mode = match choice("ENOIKO_PHOTO_ML").as_deref() {
            None | Some("builtin") => Mode::Builtin,
            Some("worker") => Mode::Worker,
            Some("off") => Mode::Off,
            Some(other) => {
                // Not the default: someone meant to change something.
                unknown("ENOIKO_PHOTO_ML", other);
                Mode::Off
            }
        };
        let by_locale = if app.i18n.default_locale.starts_with("de") {
            TagLanguage::German
        } else {
            TagLanguage::English
        };
        let tags = match choice("ENOIKO_PHOTO_ML_TAGS").as_deref() {
            None => by_locale,
            Some("de") => TagLanguage::German,
            Some("en") => TagLanguage::English,
            Some("off") => TagLanguage::Off,
            Some(other) => {
                unknown("ENOIKO_PHOTO_ML_TAGS", other);
                by_locale
            }
        };
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        Self {
            mode,
            models_dir: var("ENOIKO_PHOTO_ML_MODELS")
                .map_or_else(|| app.storage_path.join(".photo-models"), PathBuf::from),
            worker_url: var("ENOIKO_PHOTO_ML_WORKER_URL"),
            worker_token: var("ENOIKO_PHOTO_ML_WORKER_TOKEN"),
            parallel: var("ENOIKO_PHOTO_ML_THREADS")
                .and_then(|v| v.parse().ok())
                .filter(|n| *n > 0)
                // A library scan takes hours; requests keep most cores.
                .unwrap_or_else(|| (cores / 4).max(1)),
            tags,
            faces: app.features.enable_faces,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(vars: &[(&str, &str)]) -> Config {
        Config::read(&AppConfig::default(), |name| {
            vars.iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| (*v).to_owned())
        })
    }

    #[test]
    fn runs_in_process_unless_told_otherwise() {
        let c = read(&[]);
        assert_eq!((c.mode, c.tags), (Mode::Builtin, TagLanguage::English));
        assert!(c.parallel >= 1);
        assert!(c.models_dir.ends_with(".photo-models"));
        assert!(!c.faces, "faces are biometric data: only when switched on");
    }

    #[test]
    fn a_worker_is_one_setting_away_and_a_typo_switches_nothing_on() {
        let c = read(&[
            ("ENOIKO_PHOTO_ML", "Worker"),
            ("ENOIKO_PHOTO_ML_WORKER_URL", "http://ml:8090"),
            ("ENOIKO_PHOTO_ML_TAGS", "de"),
            ("ENOIKO_PHOTO_ML_THREADS", "0"),
        ]);
        assert_eq!((c.mode, c.tags), (Mode::Worker, TagLanguage::German));
        assert_eq!(c.worker_url.as_deref(), Some("http://ml:8090"));
        assert!(c.parallel >= 1);
        assert_eq!(read(&[("ENOIKO_PHOTO_ML", "wroker")]).mode, Mode::Off);
    }
}
