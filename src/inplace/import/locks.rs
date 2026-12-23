//! Files somebody locked by hand (`files_lock`).
//!
//! Those on an account's own files come with the account, those on files
//! shared with it with the shares, like reminders. Locks an editor or a
//! WebDAV client holds while a file is open end with the session.

use std::collections::HashMap;

use uuid::Uuid;

use super::report::Report;
use super::source::{Arg, Source};
use super::tags::Item;
use super::target::Target;
use crate::inplace::file_locks;

pub struct Lock {
    pub fileid: i64,
    pub token: String,
    pub created: i64,
}

/// The account's locks: on its own files, or on those of others.
pub async fn list(src: &Source, uid: &str, own: bool) -> Result<Vec<Lock>, String> {
    if !src.has_table("files_lock").await? {
        return Ok(Vec::new());
    }
    // A lock with a deadline (ttl, in seconds) would never end in Enoiko.
    let sql = format!(
        "SELECT int(l.file_id) AS fileid, l.token, int(l.creation) AS creation \
         FROM {{files_lock}} l JOIN {{filecache}} f ON f.fileid = l.file_id \
         JOIN {{storages}} s ON s.numeric_id = f.storage \
         WHERE l.user_id = ? AND l.type = 0 AND l.ttl <= 0 AND s.id {} ? ORDER BY l.id",
        if own { "=" } else { "<>" }
    );
    Ok(src
        .rows(&sql, &[Arg::S(uid), Arg::S(&src.storage_key(uid))])
        .await?
        .iter()
        .map(|r| Lock {
            fileid: r.int("fileid"),
            token: r.text("token"),
            created: r.int("creation"),
        })
        .collect())
}

/// `items`: Nextcloud fileid → what it became.
pub async fn import(
    src: &Source,
    dst: &Target,
    uid: &str,
    user: Uuid,
    items: &HashMap<i64, Item>,
    rep: &mut Report,
) -> Result<(), String> {
    for l in list(src, uid, true).await? {
        // Not one in the trash, which nobody can write anyway.
        if let Some(Item::File(id)) = items.get(&l.fileid) {
            file_locks::adopt(&dst.pool, *id, user, &l.token, l.created)
                .await
                .map_err(|e| format!("Enoiko database: {e}"))?;
            rep.locks += 1;
        }
    }
    Ok(())
}
