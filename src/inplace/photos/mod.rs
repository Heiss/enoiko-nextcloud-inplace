//! The photo catalogue: every photo in Files gets its faces, tags and a
//! vector for search by meaning, without anyone importing or sorting.
//!
//! ```text
//! storage.files ──trigger──▶ inplace.photo_queue ──▶ index ──▶ analyzer
//!                                                      │        (this process, or a worker)
//!                         faces.faces, system tags, inplace.photo_content
//!                                                      │
//!                                     search ◀─────────┘
//! ```
//!
//! Decision: `inplace/docs/decisions/photo-ml-in-rust.md`; how to run it:
//! `inplace/docs/playbooks/photo-catalogue.md`.

pub mod albums_api;
pub mod analyzer;
pub mod cities;
pub mod cli;
mod config;
pub mod facts;
mod index;
#[cfg(all(test, feature = "integration_tests"))]
mod index_tests;
pub mod library;
mod ml;
pub mod nextcloud;
pub mod search;
mod store;
mod tags;
pub mod web;
mod worker;

use std::sync::{Arc, OnceLock};

use crate::common::di::AppState;
use config::{Config, Mode};
use index::Indexer;

static CATALOGUE: OnceLock<Arc<search::Search>> = OnceLock::new();

/// Start cataloguing in the background (one seam in `main.rs`, once the
/// server's state exists). Without models, or switched off, only notes that.
pub async fn start(state: &Arc<AppState>) {
    let config = Config::from_env(&state.core.config);
    let Some(pool) = state
        .maintenance_pool
        .clone()
        .or_else(|| state.db_pool.clone())
    else {
        return;
    };
    let enabled = state.core.config.features.enable_photos;
    let analyzer = match analyzer::from_config(&config) {
        Ok(Some(analyzer)) if enabled => analyzer,
        Ok(_) => {
            if enabled && config.mode == Mode::Builtin {
                tracing::info!(
                    target: "oxicloud::photos",
                    "photo catalogue is off: no models in {} (enoiko photos fetch-models)",
                    config.models_dir.display()
                );
            }
            // The queue must not grow while nobody reads it.
            if let Err(e) = store::disable(&pool).await {
                tracing::warn!(target: "oxicloud::photos", "photo queue: {e}");
            }
            return;
        }
        Err(e) => {
            tracing::error!(target: "oxicloud::photos", "photo catalogue is off: {e}");
            return;
        }
    };
    let search = Arc::new(search::Search::new(pool.clone(), analyzer.clone()));
    if CATALOGUE.set(search).is_err() {
        return;
    }
    Indexer::new(state, pool, analyzer, config).spawn();
}

/// The running catalogue's search; none when it is off.
pub fn catalogue() -> Option<&'static Arc<search::Search>> {
    CATALOGUE.get()
}
