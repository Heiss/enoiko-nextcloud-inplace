//! Favourites on files that are not the account's own.
//!
//! Its own files bring theirs along (`super::files`). Those on files another
//! account shared with it come with the shares (`super::shares`), those in a
//! share from another server with that share (`super::account`).

use super::source::{Arg, Source};

/// What the account marked; `f` is the file's row.
const MARKED: &str = "{vcategory_to_object} o \
     JOIN {vcategory} c ON c.id = o.categoryid \
     JOIN {filecache} f ON f.fileid = o.objid";
const BY: &str = "c.uid = ? AND c.type = 'files' AND o.type = 'files' \
     AND c.category = '_$!<Favorite>!$_'";

/// Ids of files other accounts here own.
pub async fn shared(src: &Source, uid: &str) -> Result<Vec<i64>, String> {
    let sql = format!(
        "SELECT int(o.objid) AS fileid FROM {MARKED} \
         JOIN {{storages}} s ON s.numeric_id = f.storage \
         WHERE {BY} AND s.id <> ? AND s.id NOT LIKE 'shared::%' ORDER BY o.objid"
    );
    Ok(src
        .rows(&sql, &[Arg::S(uid), Arg::S(&src.storage_key(uid))])
        .await?
        .iter()
        .map(|r| r.int("fileid"))
        .collect())
}

/// Paths within the share from another server that is mounted at `place`.
pub async fn remote(src: &Source, uid: &str, place: &str) -> Result<Vec<String>, String> {
    let sql = format!(
        "SELECT f.path FROM {MARKED} JOIN {{mounts}} m ON m.storage_id = f.storage \
         WHERE {BY} AND m.user_id = ? AND m.mount_point = ? ORDER BY f.path"
    );
    let mount = format!("/{uid}/files/{}/", place.trim_matches('/'));
    Ok(src
        .rows(&sql, &[Arg::S(uid), Arg::S(uid), Arg::S(&mount)])
        .await?
        .iter()
        .map(|r| r.text("path"))
        .collect())
}
