//! Photo albums (decision `inplace/docs/decisions/nc-photo-albums.md`).
//!
//! An album and the account's own photos in it come with the account. Photos
//! of others, added by people the album is shared with, come with the shares
//! (`super::shares`): only then are the files there. Whether the owner may
//! see them is decided when the album is read.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Duration, Utc};
use uuid::Uuid;

use super::report::Report;
use super::source::{Arg, Source};
use super::tags::Item;
use super::target::Target;
use crate::inplace::photos::library;

/// One photo in one of the account's albums.
pub struct Photo {
    pub album: i64,
    pub fileid: i64,
    pub added: DateTime<Utc>,
    /// Nextcloud uid of who added it.
    pub owner: Option<String>,
}

/// Who may see one of the account's albums and add to it.
pub struct Collaborator {
    pub album: i64,
    pub kind: i64,
    /// A uid, a group id or the token of a public link, by `kind`.
    pub id: String,
}

impl Collaborator {
    pub const USER: i64 = 0;
    pub const GROUP: i64 = 1;
    pub const LINK: i64 = 3;
}

pub async fn collaborators(src: &Source, uid: &str) -> Result<Vec<Collaborator>, String> {
    if !src.has_table("photos_albums_collabs").await? {
        return Ok(Vec::new());
    }
    Ok(src
        .rows(
            "SELECT int(c.album_id) AS album, int(c.collaborator_type) AS kind, c.collaborator_id \
             FROM {photos_albums_collabs} c JOIN {photos_albums} a ON a.album_id = c.album_id \
             WHERE a.\"user\" = ? ORDER BY c.id",
            &[Arg::S(uid)],
        )
        .await?
        .iter()
        .map(|r| Collaborator {
            album: r.int("album"),
            kind: r.int("kind"),
            id: r.text("collaborator_id"),
        })
        .collect())
}

/// The photos in the account's albums: its own, or those of others.
pub async fn photos(src: &Source, uid: &str, own: bool) -> Result<Vec<Photo>, String> {
    if !src.has_table("photos_albums").await? {
        return Ok(Vec::new());
    }
    let sql = format!(
        "SELECT int(p.album_id) AS album, int(p.file_id) AS fileid, int(p.added) AS added, p.owner \
         FROM {{photos_albums_files}} p JOIN {{photos_albums}} a ON a.album_id = p.album_id \
         JOIN {{filecache}} f ON f.fileid = p.file_id \
         JOIN {{storages}} s ON s.numeric_id = f.storage \
         WHERE a.\"user\" = ? AND s.id {} ? ORDER BY p.album_file_id",
        if own { "=" } else { "<>" }
    );
    Ok(src
        .rows(&sql, &[Arg::S(uid), Arg::S(&src.storage_key(uid))])
        .await?
        .iter()
        .zip(0..)
        .map(|(r, n)| Photo {
            album: r.int("album"),
            fileid: r.int("fileid"),
            // Nextcloud counts in seconds; the row number keeps the order of
            // photos added together.
            added: DateTime::from_timestamp(r.int("added"), 0).unwrap_or_default()
                + Duration::microseconds(n),
            owner: r.opt("owner"),
        })
        .collect())
}

/// The folders the account chose for its photo page. Nobody's choice, where
/// Nextcloud shows `/Photos` only, stays none: Enoiko then shows them all
/// (decision `inplace/docs/decisions/photo-library.md`).
pub async fn source_folders(
    src: &Source,
    dst: &Target,
    uid: &str,
    user: Uuid,
    items: &HashMap<i64, Item>,
    rep: &mut Report,
) -> Result<(), String> {
    let Some(stored) = src.preference(uid, "photos", "photosSourceFolders").await? else {
        return Ok(());
    };
    let paths: Vec<String> = serde_json::from_str(&stored).unwrap_or_default();
    let mut chosen = Vec::new();
    for path in &paths {
        let path = path.trim_matches('/');
        if path.is_empty() {
            return Ok(()); // everything
        }
        let found = src
            .rows(
                "SELECT int(f.fileid) AS fileid FROM {filecache} f \
                 JOIN {storages} s ON s.numeric_id = f.storage WHERE s.id = ? AND f.path = ?",
                &[
                    Arg::S(&src.storage_key(uid)),
                    Arg::S(&format!("files/{path}")),
                ],
            )
            .await?;
        match found.first().and_then(|f| items.get(&f.int("fileid"))) {
            Some(Item::Folder(id)) => chosen.push(*id),
            _ => rep.note(format!(
                "the photo page does not look in '{path}', which is not a folder of the account's own"
            )),
        }
    }
    library::store_folders(&dst.pool, user, &chosen)
        .await
        .map_err(|e| format!("Enoiko database: {e}"))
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
    if !src.has_table("photos_albums").await? {
        return Ok(());
    }
    // Only newer versions of the app have albums that fill themselves.
    let filters = if src.has_column("photos_albums", "filters").await? {
        "text(filters)"
    } else {
        "''"
    };
    let albums = src
        .rows(
            &format!(
                "SELECT int(album_id) AS id, name, location, int(created) AS created, \
                        {filters} AS filters \
                 FROM {{photos_albums}} WHERE \"user\" = ? ORDER BY album_id"
            ),
            &[Arg::S(uid)],
        )
        .await?;
    let mut here: HashMap<i64, i64> = HashMap::new();
    let mut names = HashSet::new();
    let mut filled = 0;
    for a in &albums {
        let name = free_name(&a.text("name"), &mut names);
        let id = create(
            dst,
            user,
            a.int("id"),
            &name,
            &a.text("location"),
            DateTime::from_timestamp(a.int("created"), 0).unwrap_or_default(),
        )
        .await?;
        here.insert(a.int("id"), id);
        filled += i64::from(
            a.opt("filters")
                .is_some_and(|f| !matches!(f.trim(), "" | "[]" | "{}" | "null")),
        );
        rep.albums += 1;
    }
    for p in photos(src, uid, true).await? {
        match (here.get(&p.album), items.get(&p.fileid)) {
            (Some(album), Some(Item::File(file))) => {
                add(dst, *album, *file, p.added, None).await?;
            }
            // In the trash, or a file the report already names.
            _ => rep.left_behind(1, "photo in an album that is not there any more"),
        }
    }
    rep.left_behind(
        filled,
        "albums fill themselves by a filter in Nextcloud; the photos in them now came over",
    );
    rep.left_behind(
        photos(src, uid, false).await?.len() as i64,
        "photos of others in the account's albums: they come over with the shares",
    );
    rep.left_behind(
        collaborators(src, uid).await?.len() as i64,
        "people, groups and links the account's albums are shared with: they come over with the shares",
    );
    Ok(())
}

/// Names are unique per account in Enoiko; Nextcloud's database does not
/// promise it.
fn free_name(name: &str, taken: &mut HashSet<String>) -> String {
    let mut free = name.to_owned();
    let mut n = 2;
    while !taken.insert(free.clone()) {
        free = format!("{name} ({n})");
        n += 1;
    }
    free
}

async fn create(
    dst: &Target,
    user: Uuid,
    nc_album: i64,
    name: &str,
    location: &str,
    created: DateTime<Utc>,
) -> Result<i64, String> {
    let album: i64 = sqlx::query_scalar(
        "INSERT INTO inplace.nc_albums (user_id, name, location, created_at)
         VALUES ($1, $2, $3, $4) RETURNING id",
    )
    .bind(user)
    .bind(name)
    .bind(location)
    .bind(created)
    .fetch_one(dst.pool.as_ref())
    .await
    .map_err(db)?;
    sqlx::query(
        "INSERT INTO inplace.nc_import_albums (nc_album, album_id, user_id) VALUES ($1, $2, $3)
         ON CONFLICT (nc_album) DO UPDATE
            SET album_id = EXCLUDED.album_id, user_id = EXCLUDED.user_id",
    )
    .bind(nc_album)
    .bind(album)
    .bind(user)
    .execute(dst.pool.as_ref())
    .await
    .map_err(db)?;
    Ok(album)
}

/// The album one of Nextcloud's became, unless it was deleted since.
pub async fn find(dst: &Target, nc_album: i64) -> Result<Option<i64>, String> {
    sqlx::query_scalar(
        "SELECT a.id FROM inplace.nc_import_albums i JOIN inplace.nc_albums a ON a.id = i.album_id
          WHERE i.nc_album = $1",
    )
    .bind(nc_album)
    .fetch_optional(dst.pool.as_ref())
    .await
    .map_err(db)
}

/// `by`: who added it, when that is not the album's owner. An album shows
/// such a photo as long as that account may share the file.
pub async fn add(
    dst: &Target,
    album: i64,
    file: Uuid,
    added: DateTime<Utc>,
    by: Option<Uuid>,
) -> Result<(), String> {
    sqlx::query(
        "INSERT INTO inplace.nc_album_files (album_id, file_id, added_at, added_by)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT DO NOTHING",
    )
    .bind(album)
    .bind(file)
    .bind(added)
    .bind(by)
    .execute(dst.pool.as_ref())
    .await
    .map_err(db)?;
    Ok(())
}

fn db(e: sqlx::Error) -> String {
    format!("Enoiko database: {e}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn albums_of_one_name_get_numbers() {
        let mut taken = HashSet::new();
        let names = ["Trip", "Trip", "Trip (2)", "Trip"].map(|n| free_name(n, &mut taken));
        assert_eq!(names, ["Trip", "Trip (2)", "Trip (2) (2)", "Trip (3)"]);
    }
}
