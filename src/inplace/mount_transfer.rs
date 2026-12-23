//! `MOVE` and `COPY` across a share mount's boundary
//! ([decision](../../inplace/docs/decisions/nc-share-mounts.md), step 3).
//!
//! Upstream's handlers resolve source and destination in one chroot. A
//! transfer between the caller's own tree and a share (or between two
//! shares) has two, so [`transfer`] resolves each side in its own chroot and
//! then calls the same by-id service methods upstream's handlers use. Those
//! check the caller's grant on both ends, so moving into a read-only share
//! or out of one is refused there (403, as on Nextcloud: the share is
//! visible to the caller).
//!
//! Measured on the reference: an item moved or copied into a share belongs
//! to the share's owner afterwards. In Enoiko it lands in the owner's
//! drive, which is the same thing.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Response, StatusCode};
use uuid::Uuid;

use crate::application::dtos::folder_dto::{FolderDto, MoveFolderDto, RenameFolderDto};
use crate::application::ports::authorization_ports::AuthorizationEngine;
use crate::application::ports::file_ports::FileManagementUseCase;
use crate::application::ports::folder_ports::FolderUseCase;
use crate::common::di::AppState;
use crate::domain::services::authorization::{Permission, Resource, Subject};
use crate::infrastructure::services::path_resolver_service::ResolvedResource;
use crate::interfaces::errors::AppError;
use crate::interfaces::nextcloud::webdav_handler::{nc_resolve_or_fallback, nc_to_internal_path};

/// One side of a transfer: the chroot it is resolved in, and the path below.
pub struct Side<'a> {
    pub chroot: &'a FolderDto,
    pub subpath: &'a str,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Move,
    Copy,
}

fn status(code: StatusCode) -> Response<Body> {
    let mut r = Response::new(Body::empty());
    *r.status_mut() = code;
    r
}

/// Whether `path` is `folder` or below it (internal paths, one drive).
fn within(path: &str, folder: &str) -> bool {
    path == folder
        || path
            .strip_prefix(folder)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Run a cross-boundary `MOVE` or `COPY`. `overwrite` is the `Overwrite`
/// header (default `T`).
pub async fn transfer(
    state: &Arc<AppState>,
    caller: Uuid,
    kind: Kind,
    src: Side<'_>,
    dst: Side<'_>,
    overwrite: bool,
) -> Result<Response<Body>, AppError> {
    let apps = &state.applications;
    let src_internal = nc_to_internal_path(src.chroot, src.subpath)?;
    let source = nc_resolve_or_fallback(state, &src_internal, src.chroot.drive_id)
        .await
        .ok_or_else(|| AppError::not_found("Resource not found"))?;

    let dst_sub = dst.subpath.trim_matches('/');
    let (parent_sub, name) = dst_sub.rsplit_once('/').unwrap_or(("", dst_sub));
    if name.is_empty() {
        return Err(AppError::bad_request("Invalid Destination URL"));
    }
    let parent_internal = nc_to_internal_path(dst.chroot, parent_sub)?;
    // RFC 4918 §9.8.5 / §9.9.4: a missing destination parent is 409.
    let Ok(parent) = apps
        .folder_service
        .get_folder_by_path(&parent_internal, dst.chroot.drive_id)
        .await
    else {
        return Ok(status(StatusCode::CONFLICT));
    };

    // A folder cannot go into itself, which two mounts of one tree allow.
    if let ResolvedResource::Folder(f) = &source
        && f.drive_id == parent.drive_id
        && within(
            parent.path.trim_start_matches('/'),
            f.path.trim_start_matches('/'),
        )
    {
        return Ok(status(StatusCode::CONFLICT));
    }

    let dst_internal = nc_to_internal_path(dst.chroot, dst_sub)?;
    let existing = nc_resolve_or_fallback(state, &dst_internal, dst.chroot.drive_id).await;
    let replaced = existing.is_some();
    if let Some(existing) = existing {
        if !overwrite {
            return Ok(status(StatusCode::PRECONDITION_FAILED));
        }
        // Same as upstream's MOVE: the delete checks `Delete`; the read
        // check first keeps a hidden item hidden.
        match existing {
            ResolvedResource::File(f) => {
                let id = Uuid::parse_str(&f.id).map_err(|_| AppError::internal_error("bad id"))?;
                state
                    .authorization
                    .require(Subject::User(caller), Permission::Read, Resource::File(id))
                    .await?;
                apps.file_management_service
                    .delete_and_cleanup_with_perms(&f.id, caller)
                    .await?;
            }
            ResolvedResource::Folder(f) => {
                let id = Uuid::parse_str(&f.id).map_err(|_| AppError::internal_error("bad id"))?;
                state
                    .authorization
                    .require(
                        Subject::User(caller),
                        Permission::Read,
                        Resource::Folder(id),
                    )
                    .await?;
                apps.folder_service
                    .delete_folder_with_perms(&f.id, caller)
                    .await?;
            }
        }
    }

    let files = &apps.file_management_service;
    let folders = &apps.folder_service;
    let mut etag = None;
    match (kind, source) {
        (Kind::Move, ResolvedResource::File(f)) => {
            let mut moved = files
                .move_file_with_perms(&f.id, caller, Some(parent.id.clone()))
                .await?;
            if f.name != name {
                moved = files.rename_file_with_perms(&f.id, caller, name).await?;
            }
            etag = Some(crate::inplace::nc_etags::keep_one(state, moved).await.etag);
        }
        (Kind::Move, ResolvedResource::Folder(f)) => {
            folders
                .move_folder_with_perms(
                    &f.id,
                    MoveFolderDto {
                        parent_id: Some(parent.id.clone()),
                        on_conflict: Default::default(),
                    },
                    caller,
                )
                .await?;
            if f.name != name {
                folders
                    .rename_folder_with_perms(
                        &f.id,
                        RenameFolderDto {
                            name: name.to_string(),
                        },
                        caller,
                    )
                    .await?;
            }
        }
        (Kind::Copy, ResolvedResource::File(f)) => {
            let copy = files
                .copy_file_with_perms(
                    &f.id,
                    caller,
                    Some(parent.id.clone()),
                    Some(name.to_string()),
                )
                .await?;
            etag = Some(copy.etag);
        }
        (Kind::Copy, ResolvedResource::Folder(f)) => {
            files
                .copy_folder_tree_with_perms(
                    &f.id,
                    caller,
                    Some(parent.id.clone()),
                    Some(name.to_string()),
                )
                .await?;
        }
    }

    let mut r = status(if replaced {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::CREATED
    });
    if let Some(etag) = etag
        && let Ok(v) = format!("\"{etag}\"").parse::<axum::http::HeaderValue>()
    {
        r.headers_mut().insert(axum::http::header::ETAG, v.clone());
        r.headers_mut().insert("oc-etag", v);
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::within;

    #[test]
    fn within_is_by_segment() {
        assert!(within("a/b", "a/b"));
        assert!(within("a/b/c", "a/b"));
        assert!(!within("a/bc", "a/b"));
        assert!(!within("a", "a/b"));
    }
}
