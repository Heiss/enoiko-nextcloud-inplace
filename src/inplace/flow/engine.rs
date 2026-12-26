//! Match what was written with the rules, and tag it.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::rule::{Matcher, Request, Subject};
use super::script;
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
    change: String,
    owner: Option<Uuid>,
    path: Option<String>,
    old_path: Option<String>,
}

impl Change {
    /// The events of Nextcloud's this is to a rule with a command. Of
    /// folders only their end is one.
    fn events(&self, request: &Request) -> Vec<&'static str> {
        match (self.change.as_str(), self.object_kind.as_str()) {
            ("deleted", _) => vec![script::DELETED],
            ("created", "file") => {
                let mut events = vec![script::CREATED, script::WRITTEN];
                if request.copies(&self.name) {
                    events.push(script::COPIED);
                }
                events
            }
            ("changed", "file") => vec![script::WRITTEN],
            ("renamed", "file") => vec![script::RENAMED],
            ("tagged", "file") => vec![script::TAGGED],
            _ => Vec::new(),
        }
    }

    /// Whether rules that tag look at it.
    fn tags(&self) -> bool {
        !matches!(self.change.as_str(), "deleted" | "tagged")
    }
}

struct Ready {
    id: i64,
    owner: Option<Uuid>,
    matchers: Vec<Matcher>,
    tags: Vec<i64>,
    command: Option<String>,
    events: Vec<String>,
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
         SELECT object_kind, object_id, actor, name, mime, size, request, at,
                change, owner, path, old_path
           FROM taken ORDER BY id",
    )
    .bind(BATCH)
    .fetch_all(&mut *tx)
    .await?;
    if changes.is_empty() {
        return Ok(0);
    }
    let taken = changes.len();
    let changes = join_moves(changes);
    let rules = ready(&mut tx).await?;
    let asks = |f: fn(&Matcher) -> bool| rules.iter().flat_map(|r| &r.matchers).any(f);
    let (tags, groups, size) = (
        asks(Matcher::needs_tags),
        asks(Matcher::needs_groups),
        asks(Matcher::needs_size),
    );
    let mut groups_of: HashMap<Uuid, Vec<String>> = HashMap::new();
    let mut moved: HashSet<i64> = HashSet::new();
    let mut commands = false;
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
            .filter(|r| c.tags() && r.command.is_none())
            .filter(|r| r.owner.is_none() || r.owner == c.actor)
            .filter(|r| r.matchers.iter().all(|m| m.matches(&subject)))
            .flat_map(|r| &r.tags)
            .copied()
            .collect();
        let events = c.events(&subject.request);
        for (rule, command) in rules.iter().filter_map(|r| Some((r, r.command.as_ref()?))) {
            let due: Vec<_> = events
                .iter()
                .copied()
                .filter(|e| rule.events.iter().any(|r| r == e))
                .collect();
            if due.is_empty() || !rule.matchers.iter().all(|m| m.matches(&subject)) {
                continue;
            }
            commands = true;
            enqueue(&mut tx, c, rule.id, command, &due, &subject.request).await?;
        }
        if !wanted.is_empty() {
            moved.extend(attach(&mut tx, c.actor, object, &wanted).await?);
        }
    }
    if !moved.is_empty() {
        touch(&mut tx, &moved.into_iter().collect::<Vec<_>>()).await?;
    }
    tx.commit().await?;
    if commands {
        script::queued();
    }
    Ok(taken)
}

/// A client moves an item and gives it a new name in one request; upstream
/// does one after the other. Nextcloud's rules see it once, at its end.
fn join_moves(changes: Vec<Change>) -> Vec<Change> {
    let mut joined: Vec<Change> = Vec::with_capacity(changes.len());
    for mut c in changes {
        let first = joined.iter().rposition(|p| {
            p.object_id == c.object_id
                && p.change == "renamed"
                && c.change == "renamed"
                && p.actor == c.actor
                && c.at - p.at < chrono::TimeDelta::seconds(1)
        });
        if let Some(first) = first {
            c.old_path = joined.remove(first).old_path;
        }
        joined.push(c);
    }
    joined
}

/// Note a command to be run, once for each event.
async fn enqueue(
    tx: &mut PgConnection,
    c: &Change,
    rule: i64,
    command: &str,
    events: &[&str],
    request: &Request,
) -> sqlx::Result<()> {
    let Some(path) = &c.path else {
        return Ok(());
    };
    // They would run as commands in a line that puts quotes around a
    // placeholder. Nextcloud leaves such files out as well.
    if [Some(path), c.old_path.as_ref()]
        .into_iter()
        .flatten()
        .any(|p| p.contains("$(") || p.contains('`'))
    {
        tracing::warn!(target: "oxicloud::inplace", rule, item = %c.object_id,
            "command of a rule not run: dangerous characters in the file's name");
        return Ok(());
    }
    for event in events {
        let old_path = if *event == script::COPIED {
            request.copied_from()
        } else {
            c.old_path.clone()
        };
        sqlx::query(
            "INSERT INTO inplace.nc_flow_runs
                 (rule_id, command, event, object_kind, object_id, actor, owner, path, old_path)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(rule)
        .bind(command)
        .bind(event)
        .bind(&c.object_kind)
        .bind(c.object_id)
        .bind(c.actor)
        .bind(c.owner)
        .bind(path)
        .bind(old_path)
        .execute(&mut *tx)
        .await?;
    }
    Ok(())
}

/// The rules that can match. One with a condition nobody here understands
/// (imported, say) matches nothing, and as on Nextcloud one with a tag that
/// has been deleted sets none of its others either.
async fn ready(tx: &mut PgConnection) -> sqlx::Result<Vec<Ready>> {
    let known: HashSet<i64> = sqlx::query_scalar("SELECT id FROM inplace.nc_systemtags")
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
            Ok(_) if r.command.is_some() && !script::enabled() => {}
            Ok(_) if r.tags.iter().any(|t| !known.contains(t)) => {}
            Ok(matchers) => ready.push(Ready {
                id: r.id,
                owner: r.user_id,
                matchers,
                events: r.event_names(),
                command: r.command,
                tags: settable(tx, r.user_id, r.tags).await?,
            }),
        }
    }
    Ok(ready)
}

/// A user's rule sets only what the user may still assign.
async fn settable(
    tx: &mut PgConnection,
    owner: Option<Uuid>,
    tags: Vec<i64>,
) -> sqlx::Result<Vec<i64>> {
    let Some(owner) = owner else {
        return Ok(tags);
    };
    sqlx::query_scalar(
        "SELECT t.id FROM unnest($1::bigint[]) AS t (id)
          WHERE inplace.nc_may_assign_tag(t.id, $2)",
    )
    .bind(&tags)
    .bind(owner)
    .fetch_all(tx)
    .await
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
