//! Nextcloud's system tags: all tags, and which of an account's files and
//! folders carry them. The tags belong to the instance, so the first account
//! brings them and later ones find them (`inplace.nc_import_tags`).

use std::collections::HashMap;

use uuid::Uuid;

use super::report::Report;
use super::source::{Arg, Source};
use super::target::Target;

/// A file or folder that now exists in Enoiko.
#[derive(Clone, Copy)]
pub enum Item {
    File(Uuid),
    Folder(Uuid),
}

/// `items`: Nextcloud fileid → what it became.
pub async fn import(
    src: &Source,
    dst: &Target,
    uid: &str,
    items: &HashMap<i64, Item>,
    rep: &mut Report,
) -> Result<(), String> {
    if !src.has_table("systemtag").await? {
        return Ok(());
    }
    let rows = src
        .rows(
            "SELECT int(m.systemtagid) AS tag, int(f.fileid) AS fileid \
             FROM {systemtag_object_mapping} m JOIN {filecache} f ON text(f.fileid) = m.objectid \
             JOIN {storages} s ON s.numeric_id = f.storage \
             WHERE m.objecttype = 'files' AND s.id = ?",
            &[Arg::S(&src.storage_key(uid))],
        )
        .await?;
    let tags = tags(src, dst).await?;
    let (mut ids, mut files, mut folders) = (Vec::new(), Vec::new(), Vec::new());
    for r in &rows {
        // Without a tag: an assignment Nextcloud forgot to clean up, or a tag
        // deleted in Enoiko since. Without an item: a version or a preview,
        // or a file the report already names.
        let (Some(Some(tag)), Some(item)) = (tags.get(&r.int("tag")), items.get(&r.int("fileid")))
        else {
            continue;
        };
        let (file, folder) = match *item {
            Item::File(id) => (Some(id), None),
            Item::Folder(id) => (None, Some(id)),
        };
        ids.push(*tag);
        files.push(file);
        folders.push(folder);
    }
    let done = sqlx::query(
        "INSERT INTO inplace.nc_systemtag_objects (tag_id, file_id, folder_id)
         SELECT * FROM UNNEST($1::bigint[], $2::uuid[], $3::uuid[])
         ON CONFLICT DO NOTHING",
    )
    .bind(&ids)
    .bind(&files)
    .bind(&folders)
    .execute(dst.pool.as_ref())
    .await
    .map_err(db)?;
    rep.tagged = done.rows_affected();
    Ok(())
}

/// Bring over the tags that are not here yet. Returns Nextcloud's id →
/// Enoiko's; `None` for a tag deleted in Enoiko, which does not come back.
pub(super) async fn tags(src: &Source, dst: &Target) -> Result<HashMap<i64, Option<i64>>, String> {
    let mut known: HashMap<i64, Option<i64>> =
        sqlx::query_as::<_, (i64, Option<i64>)>("SELECT nc_id, tag_id FROM inplace.nc_import_tags")
            .fetch_all(dst.pool.as_ref())
            .await
            .map_err(db)?
            .into_iter()
            .collect();
    // `t.*`: the colour is a column only since Nextcloud 31.
    let rows = src
        .rows(
            "SELECT t.*, int(t.id) AS nc_id, int(t.visibility) AS visible, \
                    int(t.editable) AS assignable FROM {systemtag} t ORDER BY t.id",
            &[],
        )
        .await?;
    for r in rows {
        let nc_id = r.int("nc_id");
        if known.contains_key(&nc_id) {
            continue;
        }
        let id = tag(
            dst,
            nc_id,
            &r.text("name"),
            r.int("visible") != 0,
            r.int("assignable") != 0,
            &r.text("color"),
        )
        .await
        .map_err(db)?;
        known.insert(nc_id, Some(id));
    }
    Ok(known)
}

/// Enoiko's tag of that name and kind, made if need be. Nextcloud can hold
/// one name several times, for tags of different kinds. Putting those
/// together would show a hidden tag, or let everybody assign a restricted
/// one, so a taken name gets a number.
async fn tag(
    dst: &Target,
    nc_id: i64,
    name: &str,
    visible: bool,
    assignable: bool,
    color: &str,
) -> Result<i64, sqlx::Error> {
    let mut tx = dst.pool.begin().await?;
    let mut free = name.to_owned();
    let mut n = 2;
    let id = loop {
        let there: Option<(i64, bool, bool)> = sqlx::query_as(
            "SELECT id, user_visible, user_assignable FROM inplace.nc_systemtags
              WHERE LOWER(name) = LOWER($1)",
        )
        .bind(&free)
        .fetch_optional(&mut *tx)
        .await?;
        match there {
            Some((id, v, a)) if (v, a) == (visible, assignable) => break id,
            Some(_) => {
                free = format!("{name} ({n})");
                n += 1;
            }
            None => {
                break sqlx::query_scalar(
                    "INSERT INTO inplace.nc_systemtags (name, user_visible, user_assignable, color)
                     VALUES ($1, $2, $3, $4) RETURNING id",
                )
                .bind(&free)
                .bind(visible)
                .bind(assignable)
                .bind(color)
                .fetch_one(&mut *tx)
                .await?;
            }
        }
    };
    sqlx::query("INSERT INTO inplace.nc_import_tags (nc_id, tag_id) VALUES ($1, $2)")
        .bind(nc_id)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(id)
}

fn db(e: sqlx::Error) -> String {
    format!("Enoiko database: {e}")
}
