//! Rules that tag files on their own: Nextcloud's `files_automatedtagging`
//! with the conditions of its `workflowengine` (decision `nc-flow.md`).
//!
//! ```text
//! storage.files, storage.folders ──trigger──▶ inplace.nc_flow_queue ──▶ engine
//!            ▲                                  (item, actor, request)     │
//! request ── context (IP, address, client)                    inplace.nc_systemtag_objects
//! ```
//!
//! An administrator's rules count for everyone's changes, a user's own rules
//! for the changes they make themselves. [`ocs`] is Nextcloud's API for
//! them, [`web`] the one of Enoiko's own pages. A rule can also run a
//! command instead ([`script`], decision `nc-flow-scripts.md`).

pub mod context;
mod engine;
pub mod ocs;
pub mod rule;
pub mod script;
mod store;
pub mod web;

pub use store::ADMIN_GROUP;

use std::sync::Arc;
use std::time::Duration;

use sqlx::PgPool;

use crate::common::di::AppState;

/// How often the queue is looked at without a reason to.
const TICK: Duration = Duration::from_secs(2);

/// Tag what the queue holds, for as long as the server runs. Several
/// instances share the queue.
pub async fn run(state: Arc<AppState>, pool: Arc<PgPool>) {
    tokio::spawn(script::run(state, pool.clone()));
    loop {
        // Rules may come from another instance or from the importer.
        if let Err(e) = context::refresh(&pool).await {
            tracing::warn!(target: "oxicloud::inplace", error = %e, "tag rules not read");
        }
        loop {
            match engine::drain(&pool).await {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!(target: "oxicloud::inplace", error = %e, "files not tagged by rule");
                    break;
                }
            }
        }
        // A file that was just written does not wait for the tick.
        let _ = tokio::time::timeout(TICK, context::written()).await;
    }
}
