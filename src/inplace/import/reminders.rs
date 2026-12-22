//! File reminders that are still to come.
//!
//! Those on an account's own files come with the account. Those on files
//! somebody shared with it come with the shares (`super::shares`): only then
//! is the file there, and the account allowed to see it.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use uuid::Uuid;

use super::report::Report;
use super::source::{Arg, Source, timestamp};
use super::tags::Item;
use super::target::Target;
use crate::inplace::dav::systemtags::Object;
use crate::inplace::reminders;

pub struct Reminder {
    pub fileid: i64,
    pub due: Result<DateTime<Utc>, String>,
}

/// The account's reminders: on its own files, or on those of others.
pub async fn list(src: &Source, uid: &str, own: bool) -> Result<Vec<Reminder>, String> {
    if !src.has_table("files_reminders").await? {
        return Ok(Vec::new());
    }
    let sql = format!(
        "SELECT int(r.file_id) AS fileid, when(r.due_date) AS due \
         FROM {{files_reminders}} r JOIN {{filecache}} f ON f.fileid = r.file_id \
         JOIN {{storages}} s ON s.numeric_id = f.storage \
         WHERE r.user_id = ? AND bool(r.notified) = 0 AND s.id {} ? ORDER BY r.id",
        if own { "=" } else { "<>" }
    );
    Ok(src
        .rows(&sql, &[Arg::S(uid), Arg::S(&src.storage_key(uid))])
        .await?
        .iter()
        .map(|r| Reminder {
            fileid: r.int("fileid"),
            due: timestamp(&r.text("due")),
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
    for r in list(src, uid, true).await? {
        // One on a file in the trash, or one the report already names.
        let Some(item) = items.get(&r.fileid) else {
            rep.left_behind(1, "reminder on a file that is not there any more");
            continue;
        };
        let object = match *item {
            Item::File(id) => Object::File(id),
            Item::Folder(id) => Object::Folder(id),
        };
        match r.due {
            Ok(due) => {
                reminders::save(&dst.pool, user, r.fileid, object, due)
                    .await
                    .map_err(|e| format!("Enoiko database: {e}"))?;
                rep.reminders += 1;
            }
            Err(e) => rep.problem(format!("reminder on file {}: {e}", r.fileid)),
        }
    }
    let shared = list(src, uid, false).await?.len();
    rep.left_behind(
        shared as i64,
        "reminders on files shared with the account: they come over with the shares",
    );
    Ok(())
}
