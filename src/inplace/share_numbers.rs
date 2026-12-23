//! Share ids as Nextcloud's clients know them: numbers.
//!
//! A share here is the UUID of a link, a grant, a mail share or a
//! federated share; Nextcloud's clients and scripts parse the `id` of an
//! OCS share as an integer (the Android library's `remoteId` is a `long`).
//! `inplace.nc_share_ids` (layer schema step 32) hands each share UUID a
//! number on first sight. The share API answers with the number and takes
//! either: the number, or the UUID that older answers carried.
//!
//! The answers are rewritten in one place, a layer on the share routes,
//! so no renderer has to know; the parameters are resolved by `resolve`.

use std::collections::HashMap;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;
use http_body::Body as _;
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use crate::common::di::AppState;

/// What a deleted share's id carries in front, as on Nextcloud.
pub(crate) const DELETED_PREFIX: &str = "ocinternal:";

/// The largest answer that is renumbered; share lists are far smaller.
const LARGEST: u64 = 64 * 1024 * 1024;

/// The number of each share, handed out to those that have none yet.
pub async fn numbers(pool: &PgPool, ids: &[Uuid]) -> Result<HashMap<Uuid, i64>, sqlx::Error> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    sqlx::query(
        "INSERT INTO inplace.nc_share_ids (share_id) SELECT DISTINCT unnest($1::uuid[])
         ON CONFLICT (share_id) DO NOTHING",
    )
    .bind(ids)
    .execute(pool)
    .await?;
    let rows: Vec<(Uuid, i64)> =
        sqlx::query_as("SELECT share_id, id FROM inplace.nc_share_ids WHERE share_id = ANY($1)")
            .bind(ids)
            .fetch_all(pool)
            .await?;
    Ok(rows.into_iter().collect())
}

/// The importer's: `share` keeps the number it had in Nextcloud. One that
/// was imported before under this number and is gone gives it up; a share
/// that exists keeps what clients already know it by.
pub(in crate::inplace) async fn adopt(
    pool: &PgPool,
    share: Uuid,
    number: i64,
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query(
        "DELETE FROM inplace.nc_share_ids n
          WHERE n.id = $1 AND n.share_id <> $2
            AND NOT EXISTS (SELECT 1 FROM storage.role_grants g WHERE g.id = n.share_id)
            AND NOT EXISTS (SELECT 1 FROM storage.shares s WHERE s.id = n.share_id)
            AND NOT EXISTS (SELECT 1 FROM inplace.nc_federated_reshares r WHERE r.id = n.share_id)",
    )
    .bind(number)
    .bind(share)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO inplace.nc_share_ids (id, share_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
    )
    .bind(number)
    .bind(share)
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

/// The share a client names, by its number or its UUID. `None` for
/// anything else, which the caller answers as "does not exist".
pub async fn resolve(pool: &PgPool, id: &str) -> Option<Uuid> {
    if let Ok(u) = Uuid::parse_str(id) {
        return Some(u);
    }
    let n: i64 = id.parse().ok()?;
    sqlx::query_scalar("SELECT share_id FROM inplace.nc_share_ids WHERE id = $1")
        .bind(n)
        .fetch_optional(pool)
        .await
        .inspect_err(|e| {
            tracing::warn!(target: "oxicloud::inplace", error = %e, "share number lookup failed");
        })
        .ok()
        .flatten()
}

/// The share objects of an OCS answer: `data` itself or its elements.
fn shares(v: &mut Value) -> Vec<&mut serde_json::Map<String, Value>> {
    match v.pointer_mut("/ocs/data") {
        Some(Value::Array(a)) => a.iter_mut().filter_map(Value::as_object_mut).collect(),
        Some(Value::Object(o)) => vec![o],
        _ => Vec::new(),
    }
}

/// The UUID in a share's `id`, and whether it is a deleted share's.
fn uuid_of(id: &Value) -> Option<(Uuid, bool)> {
    let s = id.as_str()?;
    match s.strip_prefix(DELETED_PREFIX) {
        Some(rest) => Uuid::parse_str(rest).ok().map(|u| (u, true)),
        None => Uuid::parse_str(s).ok().map(|u| (u, false)),
    }
}

/// Every share's UUID replaced by its number, as a string like Nextcloud's.
async fn renumber(pool: &PgPool, v: &mut Value) -> Result<(), sqlx::Error> {
    let ids: Vec<Uuid> = shares(v)
        .iter()
        .filter_map(|o| o.get("id").and_then(uuid_of).map(|(u, _)| u))
        .collect();
    let numbers = numbers(pool, &ids).await?;
    for o in shares(v) {
        if let Some((u, deleted)) = o.get("id").and_then(uuid_of)
            && let Some(n) = numbers.get(&u)
        {
            let id = if deleted {
                format!("{DELETED_PREFIX}{n}")
            } else {
                n.to_string()
            };
            o.insert("id".into(), Value::String(id));
        }
    }
    Ok(())
}

/// Layer on the share routes: answers carry numbers.
pub async fn layer(State(state): State<Arc<AppState>>, request: Request, next: Next) -> Response {
    let response = next.run(request).await;
    let Some(pool) = state.db_pool.as_deref() else {
        return response;
    };
    let json = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("application/json"));
    let known = matches!(response.body().size_hint().exact(), Some(n) if n <= LARGEST);
    if !json || !known {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, LARGEST as usize).await else {
        return failed();
    };
    let Ok(mut v) = serde_json::from_slice::<Value>(&bytes) else {
        return Response::from_parts(parts, Body::from(bytes));
    };
    if let Err(e) = renumber(pool, &mut v).await {
        tracing::error!(target: "oxicloud::inplace", error = %e, "share numbering failed");
        return failed();
    }
    let Ok(text) = serde_json::to_vec(&v) else {
        return failed();
    };
    parts.headers.remove(header::CONTENT_LENGTH);
    Response::from_parts(parts, Body::from(text))
}

/// A UUID where a client expects a number would break it in a worse way.
fn failed() -> Response {
    Response::builder()
        .status(StatusCode::INTERNAL_SERVER_ERROR)
        .body(Body::empty())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn finds_the_shares_of_an_answer() {
        let u = Uuid::new_v4();
        let mut list = json!({"ocs": {"meta": {}, "data": [{"id": u.to_string()}, {"id": "7"}]}});
        assert_eq!(shares(&mut list).len(), 2);
        let mut one = json!({"ocs": {"meta": {}, "data": {"id": format!("{DELETED_PREFIX}{u}")}}});
        let found = shares(&mut one);
        assert_eq!(uuid_of(&found[0]["id"]), Some((u, true)));
        assert_eq!(uuid_of(&json!("7")), None);
        assert!(shares(&mut json!({"ocs": {"data": []}})).is_empty());
    }
}
