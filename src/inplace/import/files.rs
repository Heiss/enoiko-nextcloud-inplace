//! Files, folders, trash and favourites of one account.
//!
//! `oc_filecache` says what exists (that is what clients see), the data
//! directory holds the bytes. Every node keeps its Nextcloud `fileid`,
//! because the desktop and mobile clients key their local state on it.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use bytes::Bytes;
use futures::{StreamExt, stream};
use tokio::io::AsyncReadExt;
use uuid::Uuid;

use super::albums;
use super::locks;
use super::reminders;
use super::report::{Progress, Report};
use super::source::{Arg, Rec, Source};
use super::store::Store;
use super::tags::{self, Item};
use super::target::Target;
use crate::application::ports::storage_ports::FileWritePort;
use crate::common::mime_detect::refine_content_type;
use crate::domain::entities::drive::Drive;
use crate::domain::repositories::folder_repository::FolderRepository;
use crate::infrastructure::repositories::pg::transaction_utils::retry_on_deadlock;
use crate::infrastructure::services::audio_metadata_service::AudioMetadataService;
use crate::infrastructure::services::media_metadata_service::MediaMetadataService;
use crate::inplace::dav::versions::insert_version;
use crate::inplace::files::NC_MTIME_FLOOR_EXCLUSIVE;
use crate::inplace::nc_etags;

/// Files read and stored at the same time. Small ones mostly wait for the
/// databases.
const PARALLEL: usize = 8;
/// Bytes of a file's start handed to content sniffing.
const SNIFF: usize = 8192;
/// Distance kept above Nextcloud's highest fileid. Accounts still on
/// Nextcloud go on creating files while others already live in Enoiko, and
/// none of those ids may be taken when their turn comes.
const ID_GAP: i64 = 1_000_000_000;
/// Holds the trash while it is rebuilt; no Nextcloud name contains a slash,
/// but this one could exist, so it is random.
fn staging_name() -> String {
    format!(".nc-import-{}", Uuid::new_v4().simple())
}

struct Node {
    fileid: i64,
    /// Below the account's storage: `files/Documents/a.txt`.
    path: String,
    mime: String,
    size: i64,
    mtime: i64,
    etag: String,
    created: i64,
    encrypted: bool,
}

impl Node {
    fn from(r: &Rec) -> Self {
        Self {
            fileid: r.int("fileid"),
            path: r.text("path"),
            mime: r.text("mime"),
            size: r.int("size"),
            mtime: r.int("mtime"),
            etag: r.text("etag"),
            created: match r.int("creation_time") {
                0 => r.int("upload_time"),
                t => t,
            },
            encrypted: r.int("encrypted") != 0,
        }
    }
    fn is_dir(&self) -> bool {
        self.mime == "httpd/unix-directory"
    }
    /// A file or an old version, in place or in the trash.
    fn is_content(&self) -> bool {
        !self.is_dir()
            && (self.path.starts_with("files/")
                || self.path.starts_with("files_trashbin/files/")
                || version_of(&self.path).is_some())
    }
}

/// A file or folder that now exists in Enoiko.
struct Placed {
    fileid: i64,
    id: Uuid,
    is_dir: bool,
    mtime: i64,
    created: i64,
}

/// One entry of Nextcloud's trash.
struct Trashed {
    name: String,
    /// The folder it was deleted from, without `files/`; empty for the top.
    location: String,
    deleted: i64,
}

pub async fn import(
    src: &Source,
    dst: &Target,
    uid: &str,
    user: Uuid,
    drive: &Drive,
    rep: &mut Report,
) -> Result<(), String> {
    reserve_ids(src, dst).await?;
    let root = drive.root_folder_id;
    let mut nodes: Vec<Node> = Vec::new();
    src.each(
        "SELECT int(f.fileid) AS fileid, f.path, m.mimetype AS mime, int(f.size) AS size, \
                    int(f.mtime) AS mtime, f.etag, int(f.encrypted) AS encrypted, \
                    int(e.creation_time) AS creation_time, int(e.upload_time) AS upload_time \
             FROM {filecache} f JOIN {storages} s ON s.numeric_id = f.storage \
             JOIN {mimetypes} m ON m.id = f.mimetype \
             LEFT JOIN {filecache_extended} e ON e.fileid = f.fileid \
             WHERE s.id = ? AND f.path <> '' ORDER BY f.path",
        &[Arg::S(&src.storage_key(uid))],
        |r| nodes.push(Node::from(&r)),
    )
    .await?;
    if nodes.is_empty() {
        rep.note("the account has never signed in to Nextcloud: no files");
        return Ok(());
    }
    if nodes.iter().any(|n| n.encrypted) {
        return Err(
            "files are encrypted by Nextcloud (server-side encryption); run \
             `occ encryption:decrypt-all` first"
                .into(),
        );
    }
    let store = src.store(uid).await?;

    let mut placed: Vec<Placed> = Vec::new();
    // Path below the storage → Enoiko folder.
    let mut dirs: HashMap<String, Uuid> = HashMap::new();
    dirs.insert("files".into(), root);
    if let Some(top) = nodes.iter().find(|n| n.path == "files") {
        placed.push(top.placed(root));
    }
    let run = Run {
        dst,
        user,
        user_uid: uid,
        store: &store,
        bytes: AtomicU64::new(0),
        reused: AtomicU64::new(0),
        progress: Progress::new(nodes.iter().filter(|n| n.is_content()).map(|n| n.size)),
    };

    // ── the live tree ────────────────────────────────────────────────
    let live: Vec<&Node> = nodes
        .iter()
        .filter(|n| n.path.starts_with("files/"))
        .collect();
    run.tree(&live, &mut dirs, &mut placed, rep).await?;

    // ── the trash ────────────────────────────────────────────────────
    // Built in a scratch folder and moved to its place in one statement per
    // entry, already marked as trashed: its name may be taken there by a
    // live file, or by another deleted one.
    let bin: Vec<&Node> = nodes
        .iter()
        .filter(|n| n.path.starts_with("files_trashbin/files/"))
        .collect();
    if !bin.is_empty() {
        let scratch = dst
            .folders
            .create_folder(staging_name(), Some(root.to_string()), user)
            .await
            .map_err(|e| format!("trash: {e}"))?;
        let scratch: Uuid = scratch
            .id()
            .parse()
            .map_err(|_| "folder id is not a UUID".to_string())?;
        dirs.insert("files_trashbin/files".into(), scratch);
        let before = placed.len();
        run.tree(&bin, &mut dirs, &mut placed, rep).await?;
        let entries = trash_entries(src, uid).await?;
        let by_fileid: HashMap<i64, &Placed> =
            placed[before..].iter().map(|p| (p.fileid, p)).collect();
        for n in &bin {
            let name = &n.path["files_trashbin/files/".len()..];
            let Some(p) = by_fileid.get(&n.fileid).filter(|_| !name.contains('/')) else {
                continue;
            };
            let Some(t) = entries
                .get(name)
                .or(parse_trash_name(name).as_ref())
                .map(|t| Trashed {
                    name: t.name.clone(),
                    location: t.location.clone(),
                    deleted: t.deleted,
                })
            else {
                rep.problem(format!(
                    "trash entry '{name}': cannot tell its original name"
                ));
                continue;
            };
            let from = if t.location.is_empty() {
                "files".to_owned()
            } else {
                format!("files/{}", t.location)
            };
            // Nextcloud restores to the top when the folder is gone.
            let parent = dirs.get(&from).copied().unwrap_or(root);
            run.trash(p, &t, parent).await?;
            rep.trashed += 1;
        }
        let left: i64 = sqlx::query_scalar(
            "SELECT (SELECT COUNT(*) FROM storage.files WHERE folder_id = $1)
                  + (SELECT COUNT(*) FROM storage.folders WHERE parent_id = $1)",
        )
        .bind(scratch)
        .fetch_one(dst.pool.as_ref())
        .await
        .map_err(db)?;
        if left == 0 {
            retry_on_deadlock("nextcloud_import.scratch", || {
                sqlx::query("DELETE FROM storage.folders WHERE id = $1")
                    .bind(scratch)
                    .execute(dst.pool.as_ref())
            })
            .await
            .map_err(db)?;
        }
        let days = i64::from(dst.config.storage.trash_retention_days);
        let limit = chrono::Utc::now().timestamp() - days * 86_400;
        let old = entries.values().filter(|t| t.deleted < limit).count();
        rep.left_behind(
            old as i64,
            &format!(
                "trash entries are older than {days} days: Enoiko removes them at its next cleanup"
            ),
        );
    }

    versions(src, &run, &nodes, &placed, rep).await?;
    record_ids(dst, &placed).await?;
    stamp_times(dst, drive.id, &placed).await?;
    let etags: HashMap<i64, &str> = nodes.iter().map(|n| (n.fileid, n.etag.as_str())).collect();
    let etags: Vec<(Uuid, &str)> = placed
        .iter()
        .filter(|p| !p.is_dir)
        .filter_map(|p| Some((p.id, *etags.get(&p.fileid)?)))
        .filter(|(_, etag)| !etag.is_empty())
        .collect();
    nc_etags::record(&dst.pool, &etags).await.map_err(db)?;
    favorites(src, dst, uid, user, &placed, rep).await?;
    let items = placed
        .iter()
        .map(|p| {
            let item = if p.is_dir {
                Item::Folder(p.id)
            } else {
                Item::File(p.id)
            };
            (p.fileid, item)
        })
        .collect();
    tags::import(src, dst, uid, &items, rep).await?;
    reminders::import(src, dst, uid, user, &items, rep).await?;
    locks::import(src, dst, uid, user, &items, rep).await?;
    albums::import(src, dst, uid, user, &items, rep).await?;
    albums::source_folders(src, dst, uid, user, &items, rep).await?;

    rep.bytes = run.bytes.load(Ordering::Relaxed);
    rep.reused = run.reused.load(Ordering::Relaxed);
    if let Store::Disk(disk) = &store {
        unlisted(disk, &nodes, rep).await;
    }
    verify(dst, drive.id, &nodes, rep).await
}

impl Node {
    fn placed(&self, id: Uuid) -> Placed {
        Placed {
            fileid: self.fileid,
            id,
            is_dir: self.is_dir(),
            mtime: self.mtime,
            created: self.created,
        }
    }
}

struct Run<'a> {
    dst: &'a Target,
    user: Uuid,
    user_uid: &'a str,
    store: &'a Store,
    bytes: AtomicU64,
    reused: AtomicU64,
    progress: Progress,
}

impl Run<'_> {
    /// Create `nodes` (sorted by path, so parents come first) below the
    /// folders already in `dirs`.
    async fn tree(
        &self,
        nodes: &[&Node],
        dirs: &mut HashMap<String, Uuid>,
        placed: &mut Vec<Placed>,
        rep: &mut Report,
    ) -> Result<(), String> {
        for n in nodes.iter().filter(|n| n.is_dir()) {
            let (parent, name) = split(&n.path);
            let Some(parent) = dirs.get(parent) else {
                rep.problem(format!("{}: its folder was not imported", n.path));
                continue;
            };
            match self
                .dst
                .folders
                .create_folder(name.to_owned(), Some(parent.to_string()), self.user)
                .await
            {
                Ok(f) => {
                    let id: Uuid = f
                        .id()
                        .parse()
                        .map_err(|_| "folder id is not a UUID".to_string())?;
                    dirs.insert(n.path.clone(), id);
                    placed.push(n.placed(id));
                    rep.folders += 1;
                }
                Err(e) => rep.problem(format!("{}: {e}", n.path)),
            }
        }
        let dirs = &*dirs;
        let mut done = stream::iter(nodes.iter().filter(|n| !n.is_dir()))
            .map(|n| async move {
                let (parent, _) = split(&n.path);
                let r = match dirs.get(parent) {
                    Some(p) => self.file(n, *p).await,
                    None => Err("its folder was not imported".into()),
                };
                self.progress.step(n.size);
                (*n, r)
            })
            .buffer_unordered(PARALLEL);
        while let Some((n, r)) = done.next().await {
            match r {
                Ok(id) => {
                    placed.push(n.placed(id));
                    rep.files += 1;
                }
                Err(e) => rep.problem(format!("{}: {e}", n.path)),
            }
        }
        Ok(())
    }

    /// Get a node's bytes into the blob store. Returns their hash, with a
    /// reference held for the caller, their size, and the content type a
    /// file called `name` gets.
    async fn content(
        &self,
        n: &Node,
        name: &str,
        mime: &str,
    ) -> Result<(String, u64, String), String> {
        let (mut f, size) = self.store.open(&n.path, n.fileid).await?;
        // Cut short by a full disk, or changed behind Nextcloud's back:
        // either way not the file its clients know.
        if n.size >= 0 && n.size as u64 != size {
            return Err(format!(
                "has {size} bytes in its storage, but {} according to Nextcloud; restore it, or let \
                 `occ files:scan` accept it",
                n.size
            ));
        }
        let mut head = vec![0u8; SNIFF.min(size as usize)];
        f.read_exact(&mut head)
            .await
            .map_err(|e| format!("cannot read its content: {e}"))?;
        let mime = refine_content_type(&head, name, mime);

        let hash = match self.stored_before(n, size).await? {
            Some(h) => {
                self.reused.fetch_add(1, Ordering::Relaxed);
                h
            }
            None => {
                let rest = tokio_util::io::ReaderStream::with_capacity(f, 256 * 1024);
                let content =
                    stream::once(async move { Ok::<_, std::io::Error>(Bytes::from(head)) })
                        .chain(rest);
                let new = self
                    .dst
                    .blobs
                    .store_from_stream(content, Some(mime.clone()))
                    .await
                    .map_err(|e| format!("cannot store its content: {e}"))?;
                // Changed while it was read: Nextcloud is still running.
                if new.size() != size {
                    self.dst.blobs.release_uncommitted(new.hash()).await;
                    return Err(format!(
                        "changed while it was read ({} of {size} bytes)",
                        new.size()
                    ));
                }
                new.hash().to_owned()
            }
        };
        self.bytes.fetch_add(size, Ordering::Relaxed);
        sqlx::query(
            "INSERT INTO inplace.nc_import_content (nc_fileid, etag, size, blob_hash)
             VALUES ($1, $2, $3, $4) ON CONFLICT (nc_fileid) DO UPDATE
                SET etag = EXCLUDED.etag, size = EXCLUDED.size, blob_hash = EXCLUDED.blob_hash",
        )
        .bind(n.fileid)
        .bind(&n.etag)
        .bind(size as i64)
        .bind(&hash)
        .execute(self.dst.pool.as_ref())
        .await
        .map_err(db)?;
        Ok((hash, size, mime))
    }

    async fn file(&self, n: &Node, folder: Uuid) -> Result<Uuid, String> {
        let (_, name) = split(&n.path);
        let (hash, size, mime) = self.content(n, name, &n.mime).await?;
        // Consumes the blob reference, also when it fails.
        let file = self
            .dst
            .files
            .save_file_with_blob(
                name.to_owned(),
                Some(folder.to_string()),
                mime.clone(),
                &hash,
                size,
                self.user,
                // Nextcloud takes no older date from a client either.
                Some(n.mtime.max(NC_MTIME_FLOOR_EXCLUSIVE + 1)),
            )
            .await
            .map_err(|e| e.to_string())?;
        // What the upload path does in the background: capture dates, song
        // tags. A file without readable metadata is not a failed import.
        if MediaMetadataService::handles(&mime) {
            if let Err(e) = self.dst.media.extract_and_save(&hash, &mime).await {
                tracing::debug!(error = %e, "no media metadata");
            }
        } else if AudioMetadataService::is_audio_file(&mime)
            && let Err(e) = self.dst.audio.extract_and_save(&hash).await
        {
            tracing::debug!(error = %e, "no audio metadata");
        }
        file.id()
            .parse()
            .map_err(|_| "file id is not a UUID".to_string())
    }

    /// Store `n`, the version `ts` of `file`, which is `id` in Enoiko.
    async fn version(
        &self,
        n: &Node,
        file: &Node,
        id: Uuid,
        ts: i64,
        label: &str,
    ) -> Result<(), String> {
        let (_, name) = split(&file.path);
        let (hash, size, mime) = self.content(n, name, &file.mime).await?;
        // The owner is the author of nearly every version; Nextcloud's name
        // for another one says nothing before that account is here, too.
        let kept = insert_version(
            &self.dst.pool,
            id,
            &hash,
            size as i64,
            &mime,
            ts,
            Some(self.user),
            label,
        )
        .await;
        // The version holds its own reference now, or there is none.
        self.dst.blobs.release_uncommitted(&hash).await;
        if kept.map_err(db)? {
            Ok(())
        } else {
            Err("its content was not stored".into())
        }
    }

    /// Content an earlier run stored for this very state of the file, with
    /// a reference taken on it.
    async fn stored_before(&self, n: &Node, on_disk: u64) -> Result<Option<String>, String> {
        let hash: Option<String> = sqlx::query_scalar(
            "SELECT c.blob_hash FROM inplace.nc_import_content c
               JOIN storage.chunk_manifests m ON m.file_hash = c.blob_hash
              WHERE c.nc_fileid = $1 AND c.etag = $2 AND c.size = $3 AND c.etag <> ''",
        )
        .bind(n.fileid)
        .bind(&n.etag)
        .bind(on_disk as i64)
        .fetch_optional(self.dst.pool.as_ref())
        .await
        .map_err(db)?;
        let Some(hash) = hash else {
            return Ok(None);
        };
        // Collected since: read the file again.
        Ok(self
            .dst
            .blobs
            .add_reference(&hash)
            .await
            .is_ok()
            .then_some(hash))
    }

    async fn trash(&self, p: &Placed, t: &Trashed, parent: Uuid) -> Result<(), String> {
        let name = crate::domain::services::path_service::normalize_storage_name(&t.name);
        retry_on_deadlock("nextcloud_import.trash", || {
            self.trash_once(p, &name, t.deleted as f64, parent)
        })
        .await
        .map_err(db)
    }

    async fn trash_once(
        &self,
        p: &Placed,
        name: &str,
        deleted: f64,
        parent: Uuid,
    ) -> Result<(), sqlx::Error> {
        let mut tx = self.dst.pool.begin().await?;
        let entry = if p.is_dir {
            "UPDATE storage.folders SET name = $2, parent_id = $3, original_parent_id = $3,
                    is_trashed = TRUE, trashed_at = to_timestamp($4) WHERE id = $1"
        } else {
            "UPDATE storage.files SET name = $2, folder_id = $3, original_folder_id = $3,
                    is_trashed = TRUE, trashed_at = to_timestamp($4) WHERE id = $1"
        };
        sqlx::query(entry)
            .bind(p.id)
            .bind(name)
            .bind(parent)
            .bind(deleted)
            .execute(&mut *tx)
            .await?;
        // A folder's content goes with it, without an `original_*` of its
        // own: upstream's mark for "trashed along with the folder".
        let content: &[&str] = if p.is_dir {
            &[
                "UPDATE storage.folders f SET is_trashed = TRUE, trashed_at = to_timestamp($2)
                   FROM storage.folders r WHERE r.id = $1 AND f.lpath <@ r.lpath AND f.id <> r.id",
                "UPDATE storage.files x SET is_trashed = TRUE, trashed_at = to_timestamp($2)
                   FROM storage.folders r, storage.folders f
                  WHERE r.id = $1 AND f.lpath <@ r.lpath AND x.folder_id = f.id",
            ]
        } else {
            &[]
        };
        for sql in content {
            sqlx::query(sql)
                .bind(p.id)
                .bind(deleted)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await
    }
}

/// The old versions of the account's files, live and in the trash.
async fn versions(
    src: &Source,
    run: &Run<'_>,
    nodes: &[Node],
    placed: &[Placed],
    rep: &mut Report,
) -> Result<(), String> {
    let ids: HashMap<i64, Uuid> = placed.iter().map(|p| (p.fileid, p.id)).collect();
    let files: HashMap<&str, &Node> = nodes
        .iter()
        .filter(|n| !n.is_dir())
        .map(|n| (n.path.as_str(), n))
        .collect();
    let labels = version_labels(src, run.user_uid).await?;
    let mut orphaned = 0;
    let mut wanted = Vec::new();
    for n in nodes.iter().filter(|n| !n.is_dir()) {
        let Some((owner, ts)) = version_of(&n.path) else {
            continue;
        };
        let found = files
            .get(owner.as_str())
            .and_then(|f| Some((*f, *ids.get(&f.fileid)?)));
        match found {
            Some((file, id)) => wanted.push((n, file, id, ts)),
            None => {
                orphaned += 1;
                run.progress.step(n.size);
            }
        }
    }
    let labels = &labels;
    let mut done = stream::iter(wanted)
        .map(|(n, file, id, ts)| async move {
            let label = labels.get(&(file.fileid, ts)).map_or("", String::as_str);
            let r = run.version(n, file, id, ts, label).await;
            run.progress.step(n.size);
            (n, r)
        })
        .buffer_unordered(PARALLEL);
    while let Some((n, r)) = done.next().await {
        match r {
            Ok(()) => rep.versions += 1,
            Err(e) => rep.problem(format!("{}: {e}", n.path)),
        }
    }
    rep.left_behind(
        orphaned,
        "file versions belong to no file of the account; not imported",
    );
    Ok(())
}

/// The labels users gave to versions, by fileid and version.
async fn version_labels(src: &Source, uid: &str) -> Result<HashMap<(i64, i64), String>, String> {
    if !src.has_table("files_versions").await? {
        return Ok(HashMap::new());
    }
    Ok(src
        .rows(
            "SELECT int(v.file_id) AS file_id, int(v.\"timestamp\") AS ts, text(v.metadata) AS metadata \
             FROM {files_versions} v JOIN {filecache} f ON f.fileid = v.file_id \
             JOIN {storages} s ON s.numeric_id = f.storage WHERE s.id = ?",
            &[Arg::S(&src.storage_key(uid))],
        )
        .await?
        .iter()
        .filter_map(|r| {
            let meta: serde_json::Value = serde_json::from_str(&r.text("metadata")).ok()?;
            let label = meta.get("label")?.as_str().filter(|l| !l.is_empty())?;
            Some(((r.int("file_id"), r.int("ts")), label.to_owned()))
        })
        .collect())
}

/// The path of the file a stored version belongs to, and its timestamp.
/// `files_versions/a/b.txt.v17` belongs to `files/a/b.txt`; in the trash a
/// deleted file's own versions are `b.txt.v17.d42` for `b.txt.d42`, and those
/// inside a deleted folder keep their place in it.
fn version_of(path: &str) -> Option<(String, i64)> {
    let cut = |p: &str| {
        let (base, ts) = p.rsplit_once(".v")?;
        Some((base.to_owned(), ts.parse::<i64>().ok()?))
    };
    if let Some(p) = path.strip_prefix("files_versions/") {
        return cut(p).map(|(base, ts)| (format!("files/{base}"), ts));
    }
    let p = path.strip_prefix("files_trashbin/versions/")?;
    if p.contains('/') {
        return cut(p).map(|(base, ts)| (format!("files_trashbin/files/{base}"), ts));
    }
    let (version, deleted) = p.rsplit_once(".d")?;
    cut(version).map(|(base, ts)| (format!("files_trashbin/files/{base}.d{deleted}"), ts))
}

fn db(e: sqlx::Error) -> String {
    format!("Enoiko database: {e}")
}

fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

/// Keep the ids Enoiko hands out on its own clear of Nextcloud's.
async fn reserve_ids(src: &Source, dst: &Target) -> Result<(), String> {
    let highest = src
        .rows("SELECT int(MAX(fileid)) AS n FROM {filecache}", &[])
        .await?
        .first()
        .map_or(0, |r| r.int("n"));
    sqlx::query(
        "SELECT setval(pg_get_serial_sequence('storage.nextcloud_object_ids', 'id'), $1)
          WHERE (SELECT last_value FROM storage.nextcloud_object_ids_id_seq) <= $2",
    )
    .bind(highest + ID_GAP)
    .bind(highest)
    .execute(dst.pool.as_ref())
    .await
    .map_err(db)?;
    Ok(())
}

async fn record_ids(dst: &Target, placed: &[Placed]) -> Result<(), String> {
    let mut tx = dst.pool.begin().await.map_err(db)?;
    for part in placed.chunks(5000) {
        let nc: Vec<i64> = part.iter().map(|p| p.fileid).collect();
        let ids: Vec<Uuid> = part.iter().map(|p| p.id).collect();
        let kinds: Vec<&str> = part
            .iter()
            .map(|p| if p.is_dir { "folder" } else { "file" })
            .collect();
        // An object created in Enoiko before the first import can sit on one
        // of these ids. No client of ours knows it by that id: it moves.
        let moved = sqlx::query(
            "UPDATE storage.nextcloud_object_ids
                SET id = nextval(pg_get_serial_sequence('storage.nextcloud_object_ids', 'id'))
              WHERE id = ANY($1)",
        )
        .bind(&nc)
        .execute(&mut *tx)
        .await
        .map_err(db)?
        .rows_affected();
        if moved > 0 {
            println!(
                "  {moved} files created in Enoiko got a new Nextcloud file id; restart the server"
            );
        }
        // A running server may have numbered one of the new objects already.
        sqlx::query("DELETE FROM storage.nextcloud_object_ids WHERE object_id = ANY($1)")
            .bind(&ids)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        sqlx::query(
            "INSERT INTO storage.nextcloud_object_ids (id, object_type, object_id)
             SELECT * FROM unnest($1::bigint[], $2::text[], $3::uuid[])",
        )
        .bind(&nc)
        .bind(&kinds)
        .bind(&ids)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    }
    tx.commit().await.map_err(db)
}

/// Original dates, last: filling a folder changed its own. A folder's
/// `tree_modified_at`, which clients are shown, is moved on later by the
/// server working off `tree_etag_dirty`; our own entries there are done with.
/// That worker locks the same folders in another order, hence the retries
/// (caught by the importer suite, whose server runs during the import).
async fn stamp_times(dst: &Target, drive: Uuid, placed: &[Placed]) -> Result<(), String> {
    for is_dir in [false, true] {
        let sql = if is_dir {
            "UPDATE storage.folders t SET content_modified_at = to_timestamp(v.m),
                    tree_modified_at = to_timestamp(v.m),
                    created_at = to_timestamp(v.c)
               FROM unnest($1::uuid[], $2::float8[], $3::float8[]) AS v(id, m, c) WHERE t.id = v.id"
        } else {
            "UPDATE storage.files t SET created_at = to_timestamp(v.c)
               FROM unnest($1::uuid[], $2::float8[], $3::float8[]) AS v(id, m, c) WHERE t.id = v.id"
        };
        if is_dir {
            retry_on_deadlock("nextcloud_import.queue", || {
                sqlx::query("DELETE FROM storage.tree_etag_dirty WHERE drive_id = $1")
                    .bind(drive)
                    .execute(dst.pool.as_ref())
            })
            .await
            .map_err(db)?;
        }
        let rows: Vec<&Placed> = placed.iter().filter(|p| p.is_dir == is_dir).collect();
        for part in rows.chunks(5000) {
            let ids: Vec<Uuid> = part.iter().map(|p| p.id).collect();
            let m: Vec<f64> = part.iter().map(|p| p.mtime as f64).collect();
            // Nextcloud mostly does not know when a file was created.
            let c: Vec<f64> = part
                .iter()
                .map(|p| if p.created > 0 { p.created } else { p.mtime } as f64)
                .collect();
            retry_on_deadlock("nextcloud_import.times", || {
                sqlx::query(sql)
                    .bind(&ids)
                    .bind(&m)
                    .bind(&c)
                    .execute(dst.pool.as_ref())
            })
            .await
            .map_err(db)?;
        }
    }
    Ok(())
}

async fn favorites(
    src: &Source,
    dst: &Target,
    uid: &str,
    user: Uuid,
    placed: &[Placed],
    rep: &mut Report,
) -> Result<(), String> {
    let rows = src
        .rows(
            "SELECT int(o.objid) AS objid FROM {vcategory_to_object} o \
             JOIN {vcategory} c ON c.id = o.categoryid \
             WHERE c.uid = ? AND c.type = 'files' AND o.type = 'files' AND c.category = '_$!<Favorite>!$_'",
            &[Arg::S(uid)],
        )
        .await?;
    let by_id: HashMap<i64, &Placed> = placed.iter().map(|p| (p.fileid, p)).collect();
    let mut elsewhere = 0;
    for r in rows {
        let Some(p) = by_id.get(&r.int("objid")) else {
            // Deleted since, or in somebody else's shared folder.
            elsewhere += 1;
            continue;
        };
        sqlx::query(
            "INSERT INTO auth.user_favorites (user_id, item_id, item_type) VALUES ($1, $2, $3)
             ON CONFLICT DO NOTHING",
        )
        .bind(user)
        .bind(p.id.to_string())
        .bind(if p.is_dir { "folder" } else { "file" })
        .execute(dst.pool.as_ref())
        .await
        .map_err(db)?;
        rep.favorites += 1;
    }
    rep.left_behind(
        elsewhere,
        "favourites are not among the account's own files: those shared with it come over with the shares",
    );
    Ok(())
}

/// Nextcloud's trash table, keyed by the entry's name on disk.
async fn trash_entries(src: &Source, uid: &str) -> Result<HashMap<String, Trashed>, String> {
    Ok(src
        .rows(
            "SELECT id, \"timestamp\" AS ts, location FROM {files_trash} WHERE \"user\" = ?",
            &[Arg::S(uid)],
        )
        .await?
        .iter()
        .filter_map(|r| {
            let (name, ts) = (r.text("id"), r.text("ts"));
            let location = r.text("location");
            let location = location.trim_matches('/');
            Some((
                trash_filename(&name, &ts),
                Trashed {
                    deleted: ts.parse().ok()?,
                    location: if location == "." { "" } else { location }.to_owned(),
                    name,
                },
            ))
        })
        .collect())
}

/// `OCA\Files_Trashbin\Trashbin::getTrashFilename` of Nextcloud 35: over
/// 250 bytes, a stretch left of the middle is replaced by `_`.
fn trash_filename(name: &str, ts: &str) -> String {
    let full = format!("{name}.d{ts}");
    if full.len() <= 250 {
        return full;
    }
    let remove = full.len() - 250 + 1;
    let half = full.chars().count() / 2;
    // PHP reads a negative length as "stop that many before the end".
    let total = full.chars().count();
    let keep = if half >= remove {
        half - remove
    } else {
        total.saturating_sub(remove - half)
    };
    let start: String = full.chars().take(keep).collect();
    let end: String = full.chars().skip(half).collect();
    format!("{start}_{end}")
}

/// An entry without a table row: Nextcloud itself still lists it by its name.
fn parse_trash_name(on_disk: &str) -> Option<Trashed> {
    let (name, ts) = on_disk.rsplit_once(".d")?;
    Some(Trashed {
        name: name.to_owned(),
        location: String::new(),
        deleted: ts.parse().ok()?,
    })
}

/// Files on disk that Nextcloud does not list. No client ever saw them, so
/// they are not imported, but nobody should learn that after deleting the
/// old server.
async fn unlisted(disk: &Path, nodes: &[Node], rep: &mut Report) {
    let known: HashSet<PathBuf> = nodes.iter().map(|n| disk.join(&n.path)).collect();
    let known = Arc::new(known);
    let top = disk.join("files");
    let found = tokio::task::spawn_blocking(move || {
        let mut out = BTreeSet::new();
        let mut todo = vec![top.clone()];
        while let Some(d) = todo.pop() {
            let Ok(entries) = std::fs::read_dir(&d) else {
                out.insert(d);
                continue;
            };
            for e in entries.flatten() {
                let p = e.path();
                if !known.contains(&p) {
                    out.insert(p);
                } else if e.file_type().is_ok_and(|t| t.is_dir()) {
                    todo.push(p);
                }
            }
        }
        out
    })
    .await
    .unwrap_or_default();
    if let Some(first) = found.first() {
        let name = first.strip_prefix(disk).unwrap_or(first).display();
        rep.note(format!(
            "{} entries on disk are unknown to Nextcloud and were not imported (first: {name}); \
             `occ files:scan` makes Nextcloud list them",
            found.len()
        ));
    }
}

/// Count what arrived, from the database rather than from our own counters.
async fn verify(dst: &Target, drive: Uuid, nodes: &[Node], rep: &mut Report) -> Result<(), String> {
    sqlx::query(
        "UPDATE storage.drives SET used_bytes =
            (SELECT COALESCE(SUM(size), 0)::bigint FROM storage.files WHERE drive_id = $1) WHERE id = $1",
    )
    .bind(drive)
    .execute(dst.pool.as_ref())
    .await
    .map_err(db)?;
    let (files, missing): (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*), COUNT(*) FILTER (WHERE NOT EXISTS
                (SELECT 1 FROM storage.chunk_manifests m WHERE m.file_hash = f.blob_hash))
           FROM storage.files f WHERE f.drive_id = $1",
    )
    .bind(drive)
    .fetch_one(dst.pool.as_ref())
    .await
    .map_err(db)?;
    let wanted = nodes
        .iter()
        .filter(|n| {
            !n.is_dir()
                && (n.path.starts_with("files/") || n.path.starts_with("files_trashbin/files/"))
        })
        .count() as i64;
    if missing > 0 {
        rep.problem(format!("{missing} files have no stored content"));
    }
    if files != wanted && rep.problems.is_empty() {
        rep.problem(format!(
            "Nextcloud lists {wanted} files, Enoiko has {files}"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_trash_names_are_cut_like_nextcloud_does() {
        assert_eq!(trash_filename("a.txt", "1700000000"), "a.txt.d1700000000");
        // Expected value from Nextcloud 35.0.4's own function.
        let long = "x".repeat(200) + &"y".repeat(48);
        let cut = trash_filename(&long, "1700000000");
        assert_eq!(
            cut,
            format!(
                "{}_{}",
                "x".repeat(119),
                &format!("{long}.d1700000000")[130..]
            )
        );
    }

    #[test]
    fn versions_find_their_file() {
        let of = |p| version_of(p).unwrap();
        assert_eq!(
            of("files_versions/a/b.v1.txt.v17"),
            ("files/a/b.v1.txt".into(), 17)
        );
        assert_eq!(
            of("files_trashbin/versions/b.txt.v17.d42"),
            ("files_trashbin/files/b.txt.d42".into(), 17)
        );
        assert_eq!(
            of("files_trashbin/versions/dir.d42/b.txt.v17"),
            ("files_trashbin/files/dir.d42/b.txt".into(), 17)
        );
        assert!(version_of("files/a.v17").is_none());
        assert!(version_of("files_versions/a.txt").is_none());
    }

    #[test]
    fn an_entry_without_a_row_keeps_its_name() {
        let t = parse_trash_name("notes.d.txt.d1700000000").unwrap();
        assert_eq!((t.name.as_str(), t.deleted), ("notes.d.txt", 1_700_000_000));
        assert!(parse_trash_name("notes.txt").is_none());
    }
}
