//! The note on a share with a person or group: what the owner tells the
//! recipients. Upstream's grants have no place for one, so it is kept beside
//! the grant (`inplace.nc_grant_notes`, layer schema step 220). The note of a
//! link is in `inplace.nc_share_meta`.
//!
//! Measured on the 35.0.4 reference: `nc:note` over DAV tells a recipient the
//! note, on the shared item and on everything inside it, and several shares of
//! one item their notes line by line. The owner is not told (404).
//!
//! Decision: `inplace/docs/decisions/nc-share-api.md`.

use std::collections::HashMap;

use sqlx::PgPool;
use uuid::Uuid;

use super::dav::tag_props::{file_id, insert_props};
use super::dav::xml::escape;

/// Keep `note` with the grant `id`; an empty one is none. Also the importer's:
/// everyone else has been let change the share.
pub async fn write(pool: &PgPool, id: Uuid, note: &str) -> Result<(), sqlx::Error> {
    let sql = if note.is_empty() {
        "DELETE FROM inplace.nc_grant_notes WHERE grant_id = $1 AND $2 = ''"
    } else {
        "INSERT INTO inplace.nc_grant_notes (grant_id, note) VALUES ($1, $2)
         ON CONFLICT (grant_id) DO UPDATE SET note = EXCLUDED.note"
    };
    sqlx::query(sql).bind(id).bind(note).execute(pool).await?;
    Ok(())
}

/// The notes of the grants `ids` that have one.
pub async fn load(pool: &PgPool, ids: &[Uuid]) -> Result<HashMap<Uuid, String>, sqlx::Error> {
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT grant_id, note FROM inplace.nc_grant_notes WHERE grant_id = ANY($1)",
    )
    .bind(ids)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().collect())
}

/// Put `nc:note` into every response about something `caller` got with one.
pub async fn decorate(pool: &PgPool, caller: Uuid, blocks: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
    let ids: Vec<Option<i64>> = blocks.iter().map(|b| file_id(b)).collect();
    let wanted: Vec<i64> = ids.iter().flatten().copied().collect();
    if wanted.is_empty() {
        return blocks;
    }
    let notes = match notes_for(pool, caller, &wanted).await {
        Ok(notes) => notes,
        Err(e) => {
            // Presentational: a listing without notes beats a failed sync.
            tracing::warn!(target: "oxicloud::nc", "share notes lookup failed: {e}");
            return blocks;
        }
    };
    blocks
        .into_iter()
        .zip(ids)
        .map(|(b, id)| match id.and_then(|id| notes.get(&id)) {
            Some(note) => insert_props(b, &format!("<nc:note>{}</nc:note>", escape(note))),
            None => b,
        })
        .collect()
}

async fn notes_for(
    pool: &PgPool,
    caller: Uuid,
    nc_ids: &[i64],
) -> Result<HashMap<i64, String>, sqlx::Error> {
    // Hardly any share has a note, and clients ask in every listing: what the
    // caller got is looked up for the items only when a note exists at all.
    let rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT o.id, string_agg(n.note, E'\\n' ORDER BY g.granted_at, g.id)
           FROM storage.nextcloud_object_ids o
          CROSS JOIN LATERAL inplace.nc_grants_to($2, o.object_type, o.object_id) g
           JOIN inplace.nc_grant_notes n ON n.grant_id = g.id
          WHERE o.id = ANY($1) AND o.object_type IN ('file', 'folder')
            AND EXISTS (SELECT 1 FROM inplace.nc_grant_notes)
          GROUP BY o.id",
    )
    .bind(nc_ids)
    .bind(caller)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().collect())
}
