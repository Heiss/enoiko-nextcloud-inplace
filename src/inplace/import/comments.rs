//! Comments on files, and how far each account has read them.
//!
//! Comments come with the account whose file they are on, whoever wrote
//! them; an author who arrives later is linked then. Read marks on files of
//! others come with the shares (`super::shares`).
//!
//! Decision: `inplace/docs/decisions/nc-comments.md`.

use serde::Serialize;
use sqlx::types::Json;
use uuid::Uuid;

use super::report::Report;
use super::source::{Arg, Source, timestamp};
use super::target::Target;

/// Room left above Nextcloud's highest comment id.
const ID_GAP: i64 = 1_000_000;

#[derive(Serialize)]
struct Comment {
    id: i64,
    fileid: i64,
    actor: String,
    message: String,
    at: i64,
}

#[derive(Serialize)]
struct Marker {
    fileid: i64,
    at: i64,
}

/// What Nextcloud's file ids (`r.fileid`) stand for, among what is here: an
/// id outlives its item.
const ITEM: &str = "JOIN storage.nextcloud_object_ids o ON o.id = r.fileid
     LEFT JOIN storage.files fi ON o.object_type = 'file' AND fi.id = o.object_id
     LEFT JOIN storage.folders fo ON o.object_type = 'folder' AND fo.id = o.object_id";

/// After the account's files.
pub async fn import(
    src: &Source,
    dst: &Target,
    uid: &str,
    user: Uuid,
    rep: &mut Report,
) -> Result<(), String> {
    // On the files of accounts that came before.
    sqlx::query(
        "UPDATE inplace.nc_comments SET actor_user = $1 WHERE actor_uid = $2 AND actor_user IS NULL",
    )
    .bind(user)
    .bind(uid)
    .execute(dst.pool.as_ref())
    .await
    .map_err(db)?;
    if !src.has_table("comments").await? {
        return Ok(());
    }
    // They keep their ids: entries in the activity stream name them.
    let highest = src
        .rows("SELECT int(MAX(id)) AS n FROM {comments}", &[])
        .await?
        .first()
        .map_or(0, |r| r.int("n"));
    let moves = [
        "UPDATE inplace.nc_comments SET id = id + $1",
        "UPDATE inplace.nc_activity SET comment_id = comment_id + $1",
        "UPDATE inplace.nc_activity_queue SET comment_id = comment_id + $1",
    ];
    dst.reserve_ids("inplace.nc_comments", "id", highest, ID_GAP, &moves)
        .await?;
    let rows = src
        .rows(
            "SELECT int(c.id) AS id, int(c.object_id) AS fileid, c.actor_id, c.message, c.verb, \
                    when(c.creation_timestamp) AS at \
             FROM {comments} c JOIN {filecache} f ON text(f.fileid) = c.object_id \
             JOIN {storages} s ON s.numeric_id = f.storage \
             WHERE c.object_type = 'files' AND s.id = ? ORDER BY c.id",
            &[Arg::S(&src.storage_key(uid))],
        )
        .await?;
    let mut comments = Vec::new();
    let mut reactions = 0;
    for r in &rows {
        match r.text("verb").as_str() {
            "comment" => comments.push(Comment {
                id: r.int("id"),
                fileid: r.int("fileid"),
                actor: r.text("actor_id"),
                message: r.text("message"),
                at: timestamp(&r.text("at"))?.timestamp(),
            }),
            // "comment_deleted" only holds the place of one with replies.
            verb => reactions += i64::from(verb.starts_with("reaction")),
        }
    }
    let wanted = comments.len() as u64;
    rep.comments = sqlx::query(&format!(
        "INSERT INTO inplace.nc_comments
                (id, file_id, folder_id, actor_uid, actor_user, verb, message, created_at)
         SELECT r.id, fi.id, fo.id, r.actor, i.user_id, 'comment', r.message, to_timestamp(r.at)
           FROM jsonb_to_recordset($1)
                AS r(id bigint, fileid bigint, actor text, message text, at bigint)
           {ITEM}
           LEFT JOIN (SELECT n.nc_uid, u.id AS user_id FROM inplace.nc_imports n
                        JOIN auth.users u ON u.id = n.user_id) i ON i.nc_uid = r.actor
          WHERE coalesce(fi.id, fo.id) IS NOT NULL"
    ))
    .bind(Json(comments))
    .execute(dst.pool.as_ref())
    .await
    .map_err(db)?
    .rows_affected();
    rep.left_behind(
        (wanted - rep.comments) as i64,
        "comments on files that are not there any more",
    );
    rep.left_behind(
        reactions,
        "reactions to comments: Enoiko has no place for them",
    );
    markers(src, dst, uid, user).await?;
    Ok(())
}

/// How far the account has read, on every file that is here. Repeatable;
/// what it has read in Enoiko since counts more. Returns how many are new.
pub async fn markers(src: &Source, dst: &Target, uid: &str, user: Uuid) -> Result<u64, String> {
    if !src.has_table("comments_read_markers").await? {
        return Ok(0);
    }
    let rows = src
        .rows(
            "SELECT object_id, when(marker_datetime) AS at FROM {comments_read_markers} \
             WHERE object_type = 'files' AND user_id = ? AND marker_datetime IS NOT NULL",
            &[Arg::S(uid)],
        )
        .await?;
    let markers = rows
        .iter()
        .filter_map(|r| Some((r.text("object_id").parse().ok()?, r.text("at"))))
        .map(|(fileid, at)| {
            Ok(Marker {
                fileid,
                at: timestamp(&at)?.timestamp(),
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(sqlx::query(&format!(
        "INSERT INTO inplace.nc_comment_read_markers (user_id, file_id, folder_id, marked_at)
         SELECT $1, fi.id, fo.id, to_timestamp(r.at)
           FROM jsonb_to_recordset($2) AS r(fileid bigint, at bigint)
           {ITEM}
          WHERE coalesce(fi.id, fo.id) IS NOT NULL
         ON CONFLICT DO NOTHING"
    ))
    .bind(user)
    .bind(Json(markers))
    .execute(dst.pool.as_ref())
    .await
    .map_err(db)?
    .rows_affected())
}

fn db(e: sqlx::Error) -> String {
    format!("Enoiko database: {e}")
}
