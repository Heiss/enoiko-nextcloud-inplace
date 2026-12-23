//! `oc:share-types` and `nc:sharees` of files and folders: with whom an
//! item is shared, by which the clients draw their share marks. Upstream
//! answers both empty.
//!
//! Measured on the 35.0.4 reference: the owner is told of every share of
//! the item, whoever made it; anyone else of those with them and those they
//! made. An item inside a shared folder has none of its own.
//!
//! Decision: `inplace/docs/decisions/nc-share-api.md`.

use std::collections::{BTreeSet, HashMap};

use sqlx::PgPool;
use uuid::Uuid;

use super::tag_props::{file_id, insert_props};
use super::xml::escape;
use crate::inplace::multistatus::find_bytes;

#[derive(sqlx::FromRow)]
struct Shared {
    nc_id: i64,
    /// Nextcloud's share type.
    kind: i32,
    /// Uid, group, address, or nothing for a link.
    with_id: String,
    user_id: Option<Uuid>,
}

/// Fill both properties in every response with an `oc:fileid`.
pub async fn decorate(pool: &PgPool, caller: Uuid, blocks: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
    let ids: Vec<Option<i64>> = blocks.iter().map(|b| file_id(b)).collect();
    let wanted: Vec<i64> = ids.iter().flatten().copied().collect();
    if wanted.is_empty() {
        return blocks;
    }
    let shares = match shares_of(pool, caller, &wanted).await {
        Ok(s) => s,
        Err(e) => {
            // Presentational: a listing without marks beats a failed sync.
            tracing::warn!(target: "oxicloud::nc", "share marks lookup failed: {e}");
            return blocks;
        }
    };
    let mut by_id: HashMap<i64, (BTreeSet<i32>, String)> = HashMap::new();
    for s in shares {
        let name = match s.user_id {
            Some(user) => crate::inplace::nc_profile::display_name(Some(pool), user, &s.with_id)
                .await
                .to_string(),
            None => s.with_id.clone(),
        };
        let (types, sharees) = by_id.entry(s.nc_id).or_default();
        types.insert(s.kind);
        sharees.push_str(&format!(
            "<nc:sharee><nc:id>{}</nc:id><nc:display-name>{}</nc:display-name>\
             <nc:type>{}</nc:type></nc:sharee>",
            escape(&s.with_id),
            escape(&name),
            s.kind
        ));
    }
    blocks
        .into_iter()
        .zip(ids)
        .map(|(b, id)| match id.and_then(|id| by_id.get(&id)) {
            Some((types, sharees)) => with_shares(b, types, sharees),
            None => b,
        })
        .collect()
}

fn with_shares(mut block: Vec<u8>, types: &BTreeSet<i32>, sharees: &str) -> Vec<u8> {
    for empty in ["<oc:share-types/>", "<nc:sharees/>"] {
        if let Some(at) = find_bytes(&block, empty.as_bytes()) {
            block.drain(at..at + empty.len());
        }
    }
    let types: String = types
        .iter()
        .map(|t| format!("<oc:share-type>{t}</oc:share-type>"))
        .collect();
    insert_props(
        block,
        &format!("<oc:share-types>{types}</oc:share-types><nc:sharees>{sharees}</nc:sharees>"),
    )
}

async fn shares_of(
    pool: &PgPool,
    caller: Uuid,
    nc_ids: &[i64],
) -> Result<Vec<Shared>, sqlx::Error> {
    sqlx::query_as(
        "WITH n AS (
             SELECT o.id AS nc_id, o.object_type AS kind, o.object_id AS item,
                    EXISTS (SELECT 1 FROM storage.role_grants d
                             WHERE d.resource_type::text = 'drive'
                               AND d.resource_id = coalesce(f.drive_id, t.drive_id)
                               AND d.subject_type::text = 'user' AND d.subject_id = $2
                               AND d.role::text = 'owner') AS mine
               FROM storage.nextcloud_object_ids o
               LEFT JOIN storage.files f ON o.object_type = 'file' AND f.id = o.object_id
               LEFT JOIN storage.folders t ON o.object_type = 'folder' AND t.id = o.object_id
              WHERE o.id = ANY($1)
         )
         SELECT n.nc_id, CASE g.subject_type::text WHEN 'user' THEN 0 ELSE 1 END AS kind,
                coalesce(u.nc_uid, a.username::text, sg.name, '') AS with_id, a.id AS user_id
           FROM n
           JOIN storage.role_grants g
             ON g.resource_type::text = n.kind AND g.resource_id = n.item
            AND g.subject_type::text IN ('user', 'group') AND g.role::text <> 'owner'
            AND (g.expires_at IS NULL OR g.expires_at > now())
           LEFT JOIN auth.users a ON g.subject_type::text = 'user' AND a.id = g.subject_id
           LEFT JOIN inplace.nc_uids u ON u.user_id = a.id
           LEFT JOIN auth.subject_groups sg
             ON g.subject_type::text = 'group' AND sg.id = g.subject_id
          WHERE n.mine OR g.granted_by = $2 OR a.id = $2
             OR (sg.id IS NOT NULL AND EXISTS (
                    SELECT 1 FROM auth.subject_group_members m
                     WHERE m.group_id = sg.id AND m.member_user_id = $2))
         UNION ALL
         SELECT n.nc_id,
                CASE WHEN m.share_id IS NOT NULL THEN 4
                     WHEN r.share_id IS NOT NULL THEN 6 ELSE 3 END,
                coalesce(m.email, r.share_with, ''), NULL
           FROM n
           JOIN storage.shares s ON s.item_id = n.item::text AND s.item_type = n.kind
            AND NOT EXISTS (SELECT 1 FROM storage.role_grants e
                             WHERE e.subject_type::text = 'token' AND e.subject_id = s.id
                               AND e.expires_at <= now())
           LEFT JOIN inplace.nc_mail_shares m ON m.share_id = s.id
           LEFT JOIN inplace.nc_federated_shares r ON r.share_id = s.id
          WHERE n.mine OR s.created_by = $2
          ORDER BY 1, 2, 3",
    )
    .bind(nc_ids)
    .bind(caller)
    .fetch_all(pool)
    .await
}
