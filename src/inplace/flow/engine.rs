//! Match what was written with the rules, and tag it.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::rule::{Matcher, Request, Subject};
use super::store::{self, ADMIN_GROUP};
use crate::domain::entities::subject_group::INTERNAL_GROUP_ID;
use crate::domain::entities::user::UserRole;
use crate::inplace::dav::systemtags::{Object, attach, touch};

/// How many changes one transaction takes.
const BATCH: i64 = 200;

#[derive(Debug, sqlx::FromRow)]
struct Change {
    object_kind: String,
    object_id: Uuid,
    actor: Option<Uuid>,
    name: String,
    mime: String,
    size: Option<i64>,
    request: Option<String>,
    at: DateTime<Utc>,
}

struct Ready {
    owner: Option<Uuid>,
    matchers: Vec<Matcher>,
    tags: Vec<i64>,
}

/// Take a batch off the queue and tag it, in one transaction. Returns how
/// many changes it was.
pub async fn drain(pool: &PgPool) -> sqlx::Result<usize> {
    let mut tx = pool.begin().await?;
    let changes: Vec<Change> = sqlx::query_as(
        "WITH taken AS (
             DELETE FROM inplace.nc_flow_queue
              WHERE id IN (SELECT id FROM inplace.nc_flow_queue
                            ORDER BY id LIMIT $1 FOR UPDATE SKIP LOCKED)
             RETURNING *
         )
         SELECT object_kind, object_id, actor, name, mime, size, request, at
           FROM taken ORDER BY id",
    )
    .bind(BATCH)
    .fetch_all(&mut *tx)
    .await?;
    if changes.is_empty() {
        return Ok(0);
    }
    let rules = ready(&mut tx).await?;
    let asks = |f: fn(&Matcher) -> bool| rules.iter().flat_map(|r| &r.matchers).any(f);
    let (tags, groups, size) = (
        asks(Matcher::needs_tags),
        asks(Matcher::needs_groups),
        asks(Matcher::needs_size),
    );
    let mut groups_of: HashMap<Uuid, Vec<String>> = HashMap::new();
    let mut moved: HashSet<i64> = HashSet::new();
    for c in &changes {
        let object = if c.object_kind == "file" {
            Object::File(c.object_id)
        } else {
            Object::Folder(c.object_id)
        };
        if let (true, Some(actor)) = (groups, c.actor)
            && !groups_of.contains_key(&actor)
        {
            groups_of.insert(actor, groups_of_user(&mut tx, actor).await?);
        }
        let subject = Subject {
            name: &c.name,
            mime: &c.mime,
            size: match (c.size, object) {
                (Some(size), _) => size,
                (None, Object::Folder(id)) if size => size_of(&mut tx, id).await?,
                _ => 0,
            },
            tags: if tags {
                tags_of(&mut tx, object).await?
            } else {
                HashSet::new()
            },
            groups: c
                .actor
                .and_then(|a| groups_of.get(&a))
                .map_or(&[], Vec::as_slice),
            at: c.at,
            request: c
                .request
                .as_deref()
                .and_then(|r| serde_json::from_str::<Request>(r).ok())
                .unwrap_or_default(),
        };
        // All rules look at the item as it was written: a tag that one of
        // them sets does not count for another until the next change.
        let wanted: Vec<i64> = rules
            .iter()
            .filter(|r| r.owner.is_none() || r.owner == c.actor)
            .filter(|r| r.matchers.iter().all(|m| m.matches(&subject)))
            .flat_map(|r| &r.tags)
            .copied()
            .collect();
        if !wanted.is_empty() {
            moved.extend(attach(&mut tx, object, &wanted).await?);
        }
    }
    if !moved.is_empty() {
        touch(&mut tx, &moved.into_iter().collect::<Vec<_>>()).await?;
    }
    tx.commit().await?;
    Ok(changes.len())
}

/// The rules that can match. One with a condition nobody here understands
/// (imported, say) matches nothing, and as on Nextcloud one with a tag that
/// has been deleted sets none of its others either.
async fn ready(tx: &mut PgConnection) -> sqlx::Result<Vec<Ready>> {
    // Every tag, and whether a user may assign it.
    let known: HashMap<i64, bool> =
        sqlx::query_as("SELECT id, user_visible AND user_assignable FROM inplace.nc_systemtags")
            .fetch_all(&mut *tx)
            .await?
            .into_iter()
            .collect();
    let mut ready = Vec::new();
    for r in store::all(&mut *tx).await? {
        let matchers: Result<Vec<Matcher>, _> = r.checks.iter().map(|c| c.compile()).collect();
        match matchers {
            Err(e) => tracing::warn!(target: "oxicloud::inplace", rule = r.id, error = e,
                "tag rule skipped"),
            // No condition would mean every file.
            Ok(matchers) if matchers.is_empty() => {}
            Ok(_) if r.tags.iter().any(|t| !known.contains_key(t)) => {}
            Ok(matchers) => ready.push(Ready {
                owner: r.user_id,
                matchers,
                // A user's rule sets only what the user may still assign.
                tags: r
                    .tags
                    .into_iter()
                    .filter(|t| r.user_id.is_none() || known[t])
                    .collect(),
            }),
        }
    }
    Ok(ready)
}

async fn groups_of_user(tx: &mut PgConnection, user: Uuid) -> sqlx::Result<Vec<String>> {
    let role: Option<String> =
        sqlx::query_scalar("SELECT role::text FROM auth.users WHERE id = $1")
            .bind(user)
            .fetch_optional(&mut *tx)
            .await?;
    let mut names: Vec<String> = sqlx::query_scalar(
        "SELECT g.name::text FROM auth.subject_group_members m
           JOIN auth.subject_groups g ON g.id = m.group_id
          WHERE m.member_user_id = $1 AND g.id <> $2",
    )
    .bind(user)
    .bind(INTERNAL_GROUP_ID)
    .fetch_all(tx)
    .await?;
    if role
        .and_then(|r| UserRole::from_stored(&r))
        .is_some_and(|r| r.at_least(UserRole::Admin))
    {
        names.push(ADMIN_GROUP.to_owned());
    }
    Ok(names)
}

/// Tags of the item itself and of the folders above it.
async fn tags_of(tx: &mut PgConnection, object: Object) -> sqlx::Result<HashSet<i64>> {
    let (file, folder) = object.columns();
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT tag_id FROM inplace.nc_systemtag_objects WHERE file_id = $1
         UNION
         SELECT o.tag_id
           FROM storage.folders here
           JOIN storage.folders above ON above.lpath @> here.lpath
           JOIN inplace.nc_systemtag_objects o ON o.folder_id = above.id
          WHERE here.id = COALESCE($2, (SELECT folder_id FROM storage.files WHERE id = $1))",
    )
    .bind(file)
    .bind(folder)
    .fetch_all(tx)
    .await?;
    Ok(ids.into_iter().collect())
}

/// What all files in a folder take together.
async fn size_of(tx: &mut PgConnection, folder: Uuid) -> sqlx::Result<i64> {
    sqlx::query_scalar(
        "SELECT COALESCE(SUM(f.size), 0)::bigint
           FROM storage.folders here
           JOIN storage.folders d ON d.lpath <@ here.lpath
           JOIN storage.files f ON f.folder_id = d.id AND NOT f.is_trashed
          WHERE here.id = $1",
    )
    .bind(folder)
    .fetch_one(tx)
    .await
}
