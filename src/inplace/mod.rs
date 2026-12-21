//! The Nextcloud in-place layer's Rust code.
//!
//! Everything this fork adds on top of upstream Enoiko lives under this
//! module, so an upstream merge never conflicts with it. Upstream files
//! reach it only through the seams registered in
//! `inplace/docs/progress/seams.md`.

pub mod dav;
pub mod files;
pub mod legacy_webdav;
pub mod nc_profile;
pub mod nc_uid;
pub mod ocs_user;
pub mod props;
pub mod schema;
pub mod text_preview;
pub mod trash;
