//! The Nextcloud in-place layer's Rust code.
//!
//! Everything this fork adds on top of upstream Enoiko lives under this
//! module, so an upstream merge never conflicts with it. Upstream files
//! reach it only through the seams registered in
//! `inplace/docs/progress/seams.md`.

pub mod capabilities;
#[cfg(all(test, feature = "integration_tests"))]
mod chunk_order_tests;
pub mod dav;
pub mod files;
pub mod ical;
pub mod import;
pub mod legacy_webdav;
pub mod links;
pub mod mount_transfer;
pub mod multistatus;
pub mod nc_etags;
pub mod nc_profile;
pub mod nc_tokens;
pub mod nc_uid;
pub mod notes;
pub mod oauth2;
pub mod oauth2_api;
pub mod ocs_user;
pub mod photos;
pub mod props;
pub mod schema;
pub mod share_mounts;
pub mod shares;
pub mod text_preview;
pub mod totp;
pub mod totp_api;
pub mod trash;

use std::sync::Arc;

/// Every route the layer adds beside upstream's Nextcloud surface (DAV
/// front, Notes API, OCS share API, old link addresses) (one seam
/// in `interfaces/nextcloud/routes.rs`).
pub fn routes(
    state: Arc<crate::common::di::AppState>,
) -> axum::Router<Arc<crate::common::di::AppState>> {
    axum::Router::new()
        .merge(dav::routes(state.clone()))
        .merge(notes::routes(state.clone()))
        .merge(shares::routes(state))
        .merge(links::routes())
        .merge(oauth2::routes())
}

/// Policy declarations for those routes (one seam in
/// `interfaces/api/policy_declarations.rs`).
pub fn declare_policies(reg: &mut crate::application::services::scope_table::PolicyRegistry) {
    dav::declare_policies(reg);
    notes::declare_policies(reg);
    shares::declare_policies(reg);
}

/// The operations of [`declare_policies`], which appear in no spec.
pub fn non_spec_ops() -> Vec<crate::application::ports::scope_ports::Op> {
    let mut ops = dav::non_spec_ops();
    ops.extend(notes::non_spec_ops());
    ops.extend(shares::non_spec_ops());
    ops
}
