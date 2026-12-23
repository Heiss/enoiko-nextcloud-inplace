//! `OC-Checksum`: what a client says the checksum of its upload is, kept
//! with the file and given back on download and as `oc:checksums`.
//!
//! The desktop client checks every download against it, so that a file that
//! was damaged on the way, or on a disk, is not taken for a good one.
//! Nextcloud keeps the text as it was sent and does not verify it; so do
//! we (upstream has its own hash of every block it stores).
//!
//! It belongs to one content of one file. The row names the content, so an
//! overwrite, through whatever door, ends it without anybody's help.
//!
//! Decision: `inplace/docs/decisions/nc-checksums.md`.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use sqlx::PgPool;
use uuid::Uuid;

use super::tag_props::{file_id, insert_props};
use super::xml::escape;
use crate::common::di::AppState;

const HEADER: &str = "oc-checksum";
/// Nextcloud's column is this long; the clients send a tenth of it.
const LONGEST: usize = 255;

/// Seam (nextcloud/webdav_handler.rs): the file an answer has the content of.
#[derive(Clone)]
pub struct Served(pub String);

/// Around the protected routes: keep what comes with an upload, whole or in
/// parts, and send it along with a download.
pub async fn layer(State(state): State<Arc<AppState>>, req: Request, next: Next) -> Response {
    let put = req.method() == Method::PUT;
    let sent = (put || req.method().as_str() == "MOVE")
        .then(|| given(req.headers()))
        .flatten();
    let mut r = next.run(req).await;
    let Some(pool) = state.db_pool.as_deref() else {
        return r;
    };
    if (put || sent.is_some())
        && r.status().is_success()
        && let Some(number) = number(r.headers())
        && let Err(e) = match &sent {
            Some(text) => keep(pool, number, text).await,
            None => forget(pool, number).await,
        }
    {
        // The file is stored; without its checksum it is as one uploaded
        // by a client that sent none.
        tracing::warn!(target: "oxicloud::nc", "keeping a checksum: {e}");
    }
    if let Some(Served(id)) = r.extensions().get::<Served>().cloned()
        && r.status() == StatusCode::OK
        && let Ok(id) = Uuid::parse_str(&id)
    {
        match of(pool, id).await {
            Ok(Some(text)) => {
                if let Ok(v) = HeaderValue::from_str(&text) {
                    r.headers_mut().insert(HEADER, v);
                }
            }
            Ok(None) => {}
            Err(e) => tracing::warn!(target: "oxicloud::nc", "reading a checksum: {e}"),
        }
    }
    r
}

fn given(headers: &HeaderMap) -> Option<String> {
    let text = headers.get(HEADER)?.to_str().ok()?.trim();
    (!text.is_empty() && text.len() <= LONGEST).then(|| text.to_owned())
}

/// `OC-FileId` is the number and the instance's name behind it.
fn number(headers: &HeaderMap) -> Option<i64> {
    let id = headers.get("oc-fileid")?.to_str().ok()?;
    let end = id.find(|c: char| !c.is_ascii_digit()).unwrap_or(id.len());
    id[..end].parse().ok()
}

async fn keep(pool: &PgPool, number: i64, text: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO inplace.nc_checksums (file_id, blob_hash, checksum)
         SELECT f.id, f.blob_hash, $2
           FROM storage.nextcloud_object_ids n
           JOIN storage.files f ON f.id = n.object_id
          WHERE n.id = $1 AND n.object_type = 'file'
         ON CONFLICT (file_id) DO UPDATE
            SET blob_hash = EXCLUDED.blob_hash, checksum = EXCLUDED.checksum",
    )
    .bind(number)
    .bind(text)
    .execute(pool)
    .await?;
    Ok(())
}

/// An upload without one ends the old one, even if it brought the same bytes.
async fn forget(pool: &PgPool, number: i64) -> Result<(), sqlx::Error> {
    sqlx::query(
        "DELETE FROM inplace.nc_checksums c
          USING storage.nextcloud_object_ids n
          WHERE n.id = $1 AND n.object_type = 'file' AND c.file_id = n.object_id",
    )
    .bind(number)
    .execute(pool)
    .await?;
    Ok(())
}

async fn of(pool: &PgPool, file: Uuid) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT c.checksum
           FROM inplace.nc_checksums c
           JOIN storage.files f ON f.id = c.file_id AND f.blob_hash = c.blob_hash
          WHERE c.file_id = $1",
    )
    .bind(file)
    .fetch_optional(pool)
    .await
}

/// A copy has the same content.
pub async fn copied(pool: &PgPool, from: &str, to: &str) {
    let (Ok(from), Ok(to)) = (Uuid::parse_str(from), Uuid::parse_str(to)) else {
        return;
    };
    let done = sqlx::query(
        "INSERT INTO inplace.nc_checksums (file_id, blob_hash, checksum)
         SELECT f.id, f.blob_hash, c.checksum
           FROM inplace.nc_checksums c
           JOIN storage.files f ON f.id = $2 AND f.blob_hash = c.blob_hash
          WHERE c.file_id = $1
         ON CONFLICT (file_id) DO UPDATE
            SET blob_hash = EXCLUDED.blob_hash, checksum = EXCLUDED.checksum",
    )
    .bind(from)
    .bind(to)
    .execute(pool)
    .await;
    if let Err(e) = done {
        tracing::warn!(target: "oxicloud::nc", "copying a checksum: {e}");
    }
}

/// `oc:checksums` on the files of a listing that have one.
pub async fn decorate(pool: &PgPool, blocks: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
    let ids: Vec<Option<i64>> = blocks.iter().map(|b| file_id(b)).collect();
    let wanted: Vec<i64> = ids.iter().flatten().copied().collect();
    let rows: Result<Vec<(i64, String)>, _> = sqlx::query_as(
        "SELECT n.id, c.checksum
           FROM storage.nextcloud_object_ids n
           JOIN inplace.nc_checksums c ON c.file_id = n.object_id
           JOIN storage.files f ON f.id = c.file_id AND f.blob_hash = c.blob_hash
          WHERE n.id = ANY($1) AND n.object_type = 'file'",
    )
    .bind(&wanted)
    .fetch_all(pool)
    .await;
    let known: HashMap<i64, String> = match rows {
        Ok(rows) => rows.into_iter().collect(),
        Err(e) => {
            tracing::warn!(target: "oxicloud::nc", "reading checksums: {e}");
            return blocks;
        }
    };
    blocks
        .into_iter()
        .zip(ids)
        .map(|(b, id)| match id.and_then(|id| known.get(&id)) {
            Some(text) => insert_props(b, &property(text)),
            None => b,
        })
        .collect()
}

fn property(text: &str) -> String {
    let each: String = text
        .split_whitespace()
        .map(|c| format!("<oc:checksum>{}</oc:checksum>", escape(c)))
        .collect();
    format!("<oc:checksums>{each}</oc:checksums>")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn several_checksums_are_several_elements() {
        assert_eq!(
            property("SHA1:aa MD5:bb"),
            "<oc:checksums><oc:checksum>SHA1:aa</oc:checksum>\
             <oc:checksum>MD5:bb</oc:checksum></oc:checksums>"
        );
    }

    #[test]
    fn the_number_is_what_comes_before_the_instance() {
        let mut h = HeaderMap::new();
        h.insert("oc-fileid", "00000042ocnca".parse().unwrap());
        assert_eq!(number(&h), Some(42));
    }
}
