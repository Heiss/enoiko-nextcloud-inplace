//! The ETags files had in Nextcloud, for as long as they are unchanged.
//!
//! A desktop client downloads every file whose ETag differs from the one it
//! remembers. With Enoiko's own ETags each client would fetch its whole tree
//! again after the switch. So the importer records Nextcloud's ETag beside the
//! one Enoiko computes for the same content and date, and the Nextcloud
//! surface answers with it while the computed one is still the same. After a
//! change it differs, and Enoiko's own is sent.
//!
//! Folders have none: a changed folder ETag only makes a client list the
//! folder once.
//!
//! Decision: `inplace/docs/decisions/nc-etags-kept.md`.

use std::collections::HashMap;

use sqlx::PgPool;
use uuid::Uuid;

use crate::application::dtos::file_dto::FileDto;
use crate::common::di::AppState;
use crate::domain::entities::file::File;
use crate::infrastructure::services::path_resolver_service::ResolvedResource;

/// Seam: every place of the Nextcloud surface that shows or compares a file's
/// ETag passes its files through here first.
pub async fn keep(state: &AppState, mut files: Vec<FileDto>) -> Vec<FileDto> {
    if let Some(pool) = state.db_pool.as_deref() {
        apply(pool, &mut files).await;
    }
    files
}

/// [`keep`] for one file.
pub async fn keep_one(state: &AppState, mut file: FileDto) -> FileDto {
    if let Some(pool) = state.db_pool.as_deref() {
        apply(pool, std::slice::from_mut(&mut file)).await;
    }
    file
}

/// [`keep`] for a resolved path.
pub async fn keep_resolved(state: &AppState, r: ResolvedResource) -> ResolvedResource {
    match r {
        ResolvedResource::File(f) => ResolvedResource::File(keep_one(state, f).await),
        folder => folder,
    }
}

async fn apply(pool: &PgPool, files: &mut [FileDto]) {
    // Files on external mounts have ids that are no UUIDs, and no row.
    let ids: Vec<Uuid> = files.iter().filter_map(|f| f.id.parse().ok()).collect();
    if ids.is_empty() {
        return;
    }
    let rows: Result<Vec<(Uuid, String, String)>, _> = sqlx::query_as(
        "SELECT file_id, own_etag, nc_etag FROM inplace.nc_file_etags WHERE file_id = ANY($1)",
    )
    .bind(&ids)
    .fetch_all(pool)
    .await;
    let known: HashMap<Uuid, (String, String)> = match rows {
        Ok(rows) => rows
            .into_iter()
            .map(|(id, own, nc)| (id, (own, nc)))
            .collect(),
        Err(e) => {
            // Still right, only expensive: clients download these files.
            tracing::warn!(target: "oxicloud::inplace", error = %e,
                "Nextcloud ETags not read; sending Enoiko's own");
            return;
        }
    };
    if known.is_empty() {
        return;
    }
    for f in files {
        if let Some((own, nc)) = f.id.parse().ok().and_then(|id: Uuid| known.get(&id))
            && *own == f.etag
        {
            f.etag.clone_from(nc);
        }
    }
}

/// Record the ETags of imported files, whose content and dates are final.
pub async fn record(pool: &PgPool, etags: &[(Uuid, &str)]) -> Result<(), sqlx::Error> {
    for part in etags.chunks(5000) {
        let nc: HashMap<Uuid, &str> = part.iter().copied().collect();
        let ids: Vec<Uuid> = nc.keys().copied().collect();
        let stored: Vec<(Uuid, String, i64)> = sqlx::query_as(
            "SELECT id, blob_hash, EXTRACT(EPOCH FROM content_modified_at)::bigint
               FROM storage.files WHERE id = ANY($1)",
        )
        .bind(&ids)
        .fetch_all(pool)
        .await?;
        let ids: Vec<Uuid> = stored.iter().map(|(id, ..)| *id).collect();
        let own: Vec<String> = stored
            .iter()
            .map(|(_, hash, at)| File::compute_etag(hash, *at as u64))
            .collect();
        let nc: Vec<&str> = ids.iter().map(|id| nc[id]).collect();
        sqlx::query(
            "INSERT INTO inplace.nc_file_etags (file_id, own_etag, nc_etag)
             SELECT * FROM unnest($1::uuid[], $2::text[], $3::text[])
             ON CONFLICT (file_id) DO UPDATE
                SET own_etag = EXCLUDED.own_etag, nc_etag = EXCLUDED.nc_etag",
        )
        .bind(&ids)
        .bind(&own)
        .bind(&nc)
        .execute(pool)
        .await?;
    }
    Ok(())
}
