//! Incoming shares, mounted into the recipient's Nextcloud tree
//! ([decision](../../inplace/docs/decisions/nc-share-mounts.md)).
//!
//! In Nextcloud an item shared with a user sits in that user's tree at a path
//! the user chose. Upstream Enoiko leaves it out of the Nextcloud tree, and a
//! desktop client moved over from Nextcloud deletes its local copies of every
//! such folder. This module puts the shares back:
//!
//! * [`mounts`] lists the caller's incoming shares with their target paths
//!   (`inplace.nc_share_targets`). A grant with no row yet is placed in the
//!   root under its own name, with " (n)" added on a clash, as Nextcloud
//!   places a new share.
//! * [`enter`] runs at the start of the files handler (one seam). A request
//!   below a mount is handed back to upstream's handlers with the shared
//!   folder as the session's chroot and the rest of the path as subpath, so
//!   upstream's own authorization checks the caller's grant on every item.
//!   The answer's hrefs are mapped back into the caller's path space, and
//!   the props Nextcloud reports differently inside a share (owner,
//!   permissions, mount type) are rewritten.
//! * The mount root itself is never forwarded for `DELETE` or `MOVE`.
//!   `DELETE` hides the mount for this recipient and `MOVE` moves its
//!   target. Neither can reach the owner's data.
//! * A `PROPFIND` of a folder that contains mounts gets their entries
//!   appended to the listing.
//! * Every folder above a mount gets the mount's ETag folded into its own,
//!   so a change inside a share reaches the recipient's root.
//!
//! * `MOVE` and `COPY` across a mount boundary are run by
//!   [`crate::inplace::mount_transfer`].
//!
//! * A chunked upload whose final `MOVE` lands in a mount is written there
//!   ([`upload_target`], one seam in the uploads handler).

use std::sync::Arc;

use axum::{
    body::{Body, Bytes},
    http::{HeaderValue, Request, Response, StatusCode, header},
};
use futures::StreamExt;
use sqlx::PgPool;
use uuid::Uuid;

use crate::application::dtos::folder_dto::FolderDto;
use crate::application::ports::file_ports::FileRetrievalUseCase;
use crate::application::ports::folder_ports::FolderUseCase;
use crate::common::di::AppState;
use crate::domain::services::authorization::Subject;
use crate::inplace::grant_rights;
use crate::interfaces::errors::AppError;
use crate::interfaces::nextcloud::session::{NcSession, SharedNcSession};
use crate::interfaces::nextcloud::webdav_handler::{
    extract_nc_subpath_from_dest, nc_collection_href, nc_href, nc_resolve_or_fallback,
    nc_to_internal_path,
};

/// One incoming share, as the recipient sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    /// Path in the recipient's tree: leading `/`, no trailing `/`.
    pub target: String,
    pub is_folder: bool,
    pub resource_id: Uuid,
    /// The resource's own name in the owner's tree.
    pub name: String,
    pub owner_uid: String,
    /// What it allows, in Nextcloud's bits ([`grant_rights`]).
    pub bits: i64,
    /// Whether the recipient may pass the item on ([`crate::inplace::reshare`]).
    pub resharable: bool,
    /// The grant the mount comes from (the strongest one, when several).
    pub grant_id: Uuid,
    /// When that grant was made, Unix seconds.
    pub stime: i64,
    /// The group the grant names; `None` for a user share.
    pub group_name: Option<String>,
    /// The owner's account.
    pub owner_id: Uuid,
    /// Who made the grant: the owner, or someone who passed the item on.
    pub granted_by: Uuid,
}

impl Mount {
    /// The target without its leading `/`: a subpath in upstream's terms.
    fn subpath(&self) -> &str {
        self.target.trim_start_matches('/')
    }

    fn parent(&self) -> &str {
        parent_of(self.subpath())
    }

    /// Nextcloud's permission letters for items inside the share; `root`
    /// adds what the recipient may do to the mount itself (delete = unshare
    /// from self, rename = move the mount).
    fn permissions(&self, is_folder: bool, root: bool) -> String {
        grant_rights::letters(self.bits | self.share_right(), is_folder, root)
    }

    /// `ocs:share-permissions`: Nextcloud's numeric bits of the share, for
    /// it or an item in it.
    pub fn share_bits(&self, is_folder: bool) -> i64 {
        grant_rights::on_item(self.bits | self.share_right(), is_folder)
    }

    fn share_right(&self) -> i64 {
        if self.resharable { 16 } else { 0 }
    }
}

fn parent_of(subpath: &str) -> &str {
    subpath.rsplit_once('/').map_or("", |(p, _)| p)
}

fn db_error(e: sqlx::Error) -> AppError {
    AppError::internal_error(format!("share mounts: {e}"))
}

fn pool(state: &AppState) -> Result<Arc<PgPool>, AppError> {
    state
        .db_pool
        .clone()
        .ok_or_else(|| AppError::internal_error("no database"))
}

#[derive(sqlx::FromRow)]
struct Row {
    target: Option<String>,
    resource_type: String,
    resource_id: Uuid,
    name: String,
    owner_uid: String,
    bits: i32,
    resharable: bool,
    grant_id: Uuid,
    stime: i64,
    group_name: Option<String>,
    owner_id: Uuid,
    granted_by: Uuid,
}

impl Row {
    /// Taken out of the tree by the recipient (see [`load`]).
    fn hidden(&self) -> bool {
        self.target.as_deref() == Some("")
    }

    fn into_mount(self) -> Mount {
        Mount {
            target: self.target.unwrap_or_default(),
            is_folder: self.resource_type == "folder",
            resource_id: self.resource_id,
            name: self.name,
            owner_uid: self.owner_uid,
            bits: self.bits.into(),
            resharable: self.resharable,
            grant_id: self.grant_id,
            stime: self.stime,
            group_name: self.group_name,
            owner_id: self.owner_id,
            granted_by: self.granted_by,
        }
    }
}

/// The incoming shares the caller took out of their tree, each with the
/// place it would come back to.
pub(super) async fn hidden(state: &AppState, recipient: Uuid) -> Result<Vec<Mount>, AppError> {
    let rows = load(&*pool(state)?, recipient).await?;
    Ok(rows
        .into_iter()
        .filter(Row::hidden)
        .map(|r| {
            let mut m = r.into_mount();
            m.target = format!("/{}", m.name);
            m
        })
        .collect())
}

/// Put a hidden share back: forgotten, it is placed anew like a share that
/// just arrived.
pub(super) async fn restore(state: &AppState, recipient: Uuid, m: &Mount) -> Result<(), AppError> {
    sqlx::query(
        "DELETE FROM inplace.nc_share_targets
          WHERE recipient_id = $1 AND resource_type = $2 AND resource_id = $3 AND target IS NULL",
    )
    .bind(recipient)
    .bind(if m.is_folder { "folder" } else { "file" })
    .bind(m.resource_id)
    .execute(&*pool(state)?)
    .await
    .map_err(db_error)?;
    Ok(())
}

/// The caller's incoming user shares, with their target paths, placing new
/// ones first. Shares of the caller's own items, trashed items and hidden
/// mounts are left out.
pub async fn mounts(state: &Arc<AppState>, session: &NcSession) -> Result<Vec<Mount>, AppError> {
    mounts_of(state, session.user.id, session.chroot.as_deref()).await
}

/// Where `recipient` has the item `resource_id` that someone shares with
/// them: its target in their tree, placed now when it was not yet. On
/// Nextcloud a share has its place from the moment it is made, and the
/// sharer's list answers with it (`file_target`).
pub async fn target_of(
    state: &Arc<AppState>,
    recipient: Uuid,
    resource_id: Uuid,
) -> Option<String> {
    use crate::domain::repositories::drive_repository::DriveRepository;
    let pool = state.db_pool.as_deref()?;
    let placed: Option<Option<String>> = sqlx::query_scalar(
        "SELECT target FROM inplace.nc_share_targets WHERE recipient_id = $1 AND resource_id = $2",
    )
    .bind(recipient)
    .bind(resource_id)
    .fetch_optional(pool)
    .await
    .ok()?;
    if let Some(target) = placed {
        return target;
    }
    let drive = state
        .drive_repo
        .find_default_for_user(recipient)
        .await
        .ok()?;
    let home = state
        .applications
        .folder_service
        .get_folder(&drive.drive.root_folder_id.to_string())
        .await
        .ok()?;
    let all = mounts_of(state, recipient, Some(&home)).await.ok()?;
    all.into_iter()
        .find(|m| m.resource_id == resource_id)
        .map(|m| m.target)
}

async fn mounts_of(
    state: &Arc<AppState>,
    recipient: Uuid,
    chroot: Option<&FolderDto>,
) -> Result<Vec<Mount>, AppError> {
    let pool = pool(state)?;
    let rows = load(&pool, recipient).await?;
    let mut out = Vec::new();
    let mut unplaced = Vec::new();
    for r in rows {
        let hidden = r.hidden();
        let placed = r.target.is_some();
        let m = r.into_mount();
        match (placed, hidden) {
            (true, false) => out.push(m),
            (true, true) => {}
            (false, _) => unplaced.push(m),
        }
    }
    if !unplaced.is_empty() {
        let chroot =
            chroot.ok_or_else(|| AppError::internal_error("no home folder to place shares in"))?;
        for mut m in unplaced {
            m.target = place(state, &pool, chroot, recipient, &m, &out).await?;
            out.push(m);
        }
    }
    Ok(out)
}

async fn load(pool: &PgPool, recipient: Uuid) -> Result<Vec<Row>, AppError> {
    // Grants to the recipient and to every group they belong to, nested
    // groups included. A resource reached more than once is one mount with
    // what all of them allow together, as Nextcloud merges a user share and
    // a group share of the same node; it goes by the grant with the strongest
    // role (the enum sorts strongest first).
    //
    // `t.target IS NULL` with a row = hidden by the recipient (`''` here);
    // no row = not placed yet (NULL here). The importer writes one row per
    // member of a group share, so the key never names the group.
    sqlx::query_as::<_, Row>(
        "WITH RECURSIVE groups(group_id) AS (
             SELECT sgm.group_id FROM auth.subject_group_members sgm
              WHERE sgm.member_user_id = $1
             UNION
             SELECT sgm.group_id FROM auth.subject_group_members sgm
               JOIN groups ON sgm.member_group_id = groups.group_id
         ),
         reached AS (
             SELECT DISTINCT ON (g.resource_type::text, g.resource_id)
                    g.resource_type::text AS resource_type, g.resource_id,
                    bit_or(COALESCE(n.bits, inplace.nc_role_bits(g.role))) OVER (
                        PARTITION BY g.resource_type::text, g.resource_id) AS bits,
                    g.granted_at, g.id AS grant_id,
                    g.subject_type::text AS subject_type, g.subject_id,
                    g.granted_by
               FROM storage.role_grants g
               LEFT JOIN inplace.nc_grant_rights n ON n.grant_id = g.id
              WHERE ((g.subject_type::text = 'user' AND g.subject_id = $1)
                  OR (g.subject_type::text = 'group'
                      AND g.subject_id IN (SELECT group_id FROM groups)))
                AND (g.expires_at IS NULL OR g.expires_at > now())
              ORDER BY g.resource_type::text, g.resource_id, g.role ASC, g.granted_at
         )
         SELECT CASE WHEN t.recipient_id IS NULL THEN NULL ELSE COALESCE(t.target, '') END AS target,
                r.resource_type, r.resource_id,
                COALESCE(fo.name, fi.name) AS name,
                COALESCE(n.nc_uid, u.username) AS owner_uid,
                r.bits, r.grant_id,
                EXISTS (SELECT 1 FROM inplace.nc_reshare_roles($1, r.resource_type, r.resource_id))
                    AS resharable,
                EXTRACT(EPOCH FROM r.granted_at)::bigint AS stime,
                sg.name::text AS group_name, u.id AS owner_id, r.granted_by
           FROM reached r
           LEFT JOIN auth.subject_groups sg
                  ON r.subject_type = 'group' AND sg.id = r.subject_id
           LEFT JOIN storage.folders fo ON r.resource_type = 'folder' AND fo.id = r.resource_id
           LEFT JOIN storage.files fi ON r.resource_type = 'file' AND fi.id = r.resource_id
           JOIN storage.drives d ON d.id = COALESCE(fo.drive_id, fi.drive_id)
           JOIN auth.users u ON u.id = d.default_for_user
           LEFT JOIN inplace.nc_uids n ON n.user_id = u.id
           LEFT JOIN inplace.nc_share_targets t
                  ON t.recipient_id = $1
                 AND t.resource_type = r.resource_type
                 AND t.resource_id = r.resource_id
          WHERE d.kind = 'personal' AND d.default_for_user <> $1
            AND NOT COALESCE(fo.is_trashed, fi.is_trashed, FALSE)
          ORDER BY r.granted_at, r.resource_id",
    )
    .bind(recipient)
    .fetch_all(pool)
    .await
    .map_err(db_error)
}

/// Place a new share in the recipient's root: its own name, or "name (n)"
/// when the root already holds that name or another mount does.
async fn place(
    state: &Arc<AppState>,
    pool: &PgPool,
    chroot: &FolderDto,
    recipient: Uuid,
    m: &Mount,
    placed: &[Mount],
) -> Result<String, AppError> {
    let (stem, ext) = split_ext(&m.name, m.is_folder);
    let mut n = 1;
    let target = loop {
        let name = if n == 1 {
            m.name.clone()
        } else {
            format!("{stem} ({n}){ext}")
        };
        let taken = placed.iter().any(|p| p.subpath() == name)
            || own_exists(state, chroot, &name).await?
            || target_taken(pool, recipient, &format!("/{name}")).await?;
        if !taken {
            break format!("/{name}");
        }
        n += 1;
    };
    sqlx::query(
        "INSERT INTO inplace.nc_share_targets (recipient_id, resource_type, resource_id, target)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (recipient_id, resource_type, resource_id) DO NOTHING",
    )
    .bind(recipient)
    .bind(if m.is_folder { "folder" } else { "file" })
    .bind(m.resource_id)
    .bind(&target)
    .execute(pool)
    .await
    .map_err(db_error)?;
    Ok(target)
}

/// `("report", ".pdf")` for a file, the whole name for a folder, as
/// Nextcloud numbers a clash before the extension.
fn split_ext(name: &str, is_folder: bool) -> (&str, &str) {
    if is_folder {
        return (name, "");
    }
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

async fn own_exists(
    state: &Arc<AppState>,
    chroot: &FolderDto,
    subpath: &str,
) -> Result<bool, AppError> {
    let internal = nc_to_internal_path(chroot, subpath)?;
    Ok(nc_resolve_or_fallback(state, &internal, chroot.drive_id)
        .await
        .is_some())
}

async fn target_taken(pool: &PgPool, recipient: Uuid, target: &str) -> Result<bool, AppError> {
    let row: Option<(i32,)> = sqlx::query_as(
        "SELECT 1 FROM inplace.nc_share_targets WHERE recipient_id = $1 AND target = $2",
    )
    .bind(recipient)
    .bind(target)
    .fetch_optional(pool)
    .await
    .map_err(db_error)?;
    Ok(row.is_some())
}

/// Whose quota a write into `drive` counts against: on Nextcloud the
/// owner's, also when a recipient writes into a share. A drive that is no
/// one's personal drive keeps upstream's rule (the caller's).
/// Seam: the PUT of `interfaces::nextcloud::webdav_handler`.
pub async fn quota_owner(state: &AppState, drive: Uuid, caller: Uuid) -> Uuid {
    let Some(pool) = state.db_pool.as_deref() else {
        return caller;
    };
    sqlx::query_scalar::<_, Option<Uuid>>(
        "SELECT default_for_user FROM storage.drives WHERE id = $1 AND kind = 'personal'",
    )
    .bind(drive)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .flatten()
    .unwrap_or(caller)
}

/// The mount `subpath` is in, and the rest of the path below its root.
/// The longest target wins (a share may be placed inside a shared
/// folder's target path only by its own recipient, but be exact anyway).
pub fn find<'a>(mounts: &'a [Mount], subpath: &str) -> Option<(&'a Mount, String)> {
    let sub = subpath.trim_matches('/');
    mounts
        .iter()
        .filter_map(|m| {
            let t = m.subpath();
            if sub == t {
                Some((m, String::new()))
            } else {
                sub.strip_prefix(t)
                    .and_then(|rest| rest.strip_prefix('/'))
                    .map(|rest| (m, rest.to_owned()))
            }
        })
        .max_by_key(|(m, _)| m.target.len())
}

// ─── the seam ────────────────────────────────────────────────────────────

/// What the files handler does with a request.
pub enum Entered {
    /// Not about a mount: upstream handles it as it is.
    Own(Request<Body>, SharedNcSession, String, Option<Listing>),
    /// Below a mount: upstream handles it with this session and subpath,
    /// then [`Inside::map`] maps the answer back.
    Inside(Request<Body>, SharedNcSession, String, Inside),
    /// Answered here (mount root DELETE/MOVE, refused transfers).
    Done(Response<Body>),
}

/// Mounts directly inside a folder being listed, to append to its listing.
pub struct Listing {
    /// Mounts directly in the listed folder: their entries are appended.
    entries: Vec<Mount>,
    /// Mounts anywhere below it: their ETags fold into their ancestors'.
    below: Vec<Mount>,
    session: SharedNcSession,
}

/// How to map an answer from inside a mount back to the caller's paths.
pub struct Inside {
    rules: Vec<Rule>,
}

/// Decide how a files request is served. Cheap when the caller has no
/// incoming shares: one indexed query.
pub async fn enter(
    state: &Arc<AppState>,
    req: Request<Body>,
    session: SharedNcSession,
    subpath: String,
) -> Result<Entered, AppError> {
    let mounts = mounts(state, &session).await?;
    if mounts.is_empty() {
        return Ok(Entered::Own(req, session, subpath, None));
    }
    let method = req.method().as_str().to_owned();
    let dest = req
        .headers()
        .get("destination")
        .and_then(|v| v.to_str().ok())
        .and_then(|d| extract_nc_subpath_from_dest(d, &session.raw_username));
    let dest_mount = dest.as_deref().and_then(|d| find(&mounts, d));
    let Some((mount, rest)) = find(&mounts, &subpath) else {
        if let Some((dm, dest_rest)) = &dest_mount {
            return cross(
                state,
                &session,
                transfer_of(&req),
                (None, &subpath),
                (Some(dm), dest_rest),
            )
            .await
            .map(Entered::Done);
        }
        let folder = subpath.trim_matches('/').to_owned();
        let below: Vec<Mount> = mounts
            .iter()
            .filter(|m| is_below(m.subpath(), &folder))
            .cloned()
            .collect();
        let listing = (method == "PROPFIND" && !below.is_empty()).then(|| Listing {
            entries: if depth_one(&req) {
                below
                    .iter()
                    .filter(|m| m.parent() == folder)
                    .cloned()
                    .collect()
            } else {
                Vec::new()
            },
            below,
            session: session.clone(),
        });
        return Ok(Entered::Own(req, session, subpath, listing));
    };
    let mount = mount.clone();
    let attributes = crate::inplace::share_attributes::load_one(state, mount.grant_id).await;
    if crate::inplace::share_attributes::refuses(state, &method, attributes.as_ref()).await {
        tracing::info!(
            target: "audit",
            event = "nc_share.rejected",
            reason = "view_only",
            caller_id = %session.user.id,
            grant_id = %mount.grant_id,
            method = %method,
            "👮🏻‍♂️ download or copy below a view-only share refused",
        );
        return Ok(Entered::Done(crate::inplace::share_attributes::refusal()));
    }
    if rest.is_empty() {
        match method.as_str() {
            "DELETE" => return hide(state, &session, &mount).await.map(Entered::Done),
            "MOVE" => {
                let Some(dest) = dest else {
                    return Err(AppError::bad_request("Destination header missing"));
                };
                return move_mount(state, &session, &mounts, &mount, &dest)
                    .await
                    .map(Entered::Done);
            }
            _ => {}
        }
    }
    // A transfer inside this mount is upstream's; one that leaves it
    // crosses a storage boundary (src/inplace/mount_transfer.rs).
    let mut req = req;
    if let Some(dest) = dest.as_deref() {
        match &dest_mount {
            Some((dm, dest_rest))
                if dm.resource_id == mount.resource_id && !dest_rest.is_empty() =>
            {
                let inner = nc_href(&session.raw_username, dest_rest);
                if let Ok(v) = HeaderValue::from_str(&inner) {
                    req.headers_mut().insert("destination", v);
                }
            }
            Some((dm, dest_rest)) => {
                return cross(
                    state,
                    &session,
                    transfer_of(&req),
                    (Some(&mount), &rest),
                    (Some(dm), dest_rest),
                )
                .await
                .map(Entered::Done);
            }
            None => {
                return cross(
                    state,
                    &session,
                    transfer_of(&req),
                    (Some(&mount), &rest),
                    (None, dest),
                )
                .await
                .map(Entered::Done);
            }
        }
    }
    let (chroot, inner_sub) = mount_chroot(state, &session, &mount).await?;
    let inner = SharedNcSession::from_arc(Arc::new(NcSession {
        user: session.user.clone(),
        raw_username: session.raw_username.clone(),
        chroot: Some(Arc::new(chroot)),
    }));
    let at_root = rest.is_empty();
    let inner_sub = match (inner_sub, rest.is_empty()) {
        (Some(file_name), _) => file_name,
        (None, _) => rest,
    };
    let mut rules = rules_for(
        &session.raw_username,
        &session.user.username,
        &mount,
        at_root,
    );
    rules.extend(attributes_rule(attributes.as_ref()));
    Ok(Entered::Inside(req, inner, inner_sub, Inside { rules }))
}

fn depth_one(req: &Request<Body>) -> bool {
    req.headers()
        .get("depth")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|d| d.trim() == "1")
}

/// Replacing a mount root by a transfer would overwrite the owner's shared
/// item as a whole; Nextcloud refuses it too.
fn refuse_transfer() -> Response<Body> {
    let mut r = Response::new(Body::from(
        "A shared item cannot be replaced by moving or copying onto it",
    ));
    *r.status_mut() = StatusCode::FORBIDDEN;
    r
}

/// The chroot and subpath one side of a transfer resolves in: a mount's
/// (with the path below it), or the caller's own.
pub(super) async fn side(
    state: &Arc<AppState>,
    session: &NcSession,
    mount: Option<&Mount>,
    sub: &str,
) -> Result<(FolderDto, String), AppError> {
    let Some(m) = mount else {
        return Ok((session.require_chroot()?.clone(), sub.to_owned()));
    };
    match mount_chroot(state, session, m).await? {
        (chroot, Some(file_name)) if sub.is_empty() => Ok((chroot, file_name)),
        (_, Some(_)) => Err(AppError::not_found("Resource not found")),
        (chroot, None) => Ok((chroot, sub.to_owned())),
    }
}

/// Seam (uploads handler): where a chunked upload whose final `MOVE` lands
/// at `dest_subpath` is written. `None` for the caller's own tree; inside a
/// mount, the mount's chroot and the path below it, so the write is
/// authorized against the caller's grant like any write below a mount.
pub async fn upload_target(
    state: &Arc<AppState>,
    session: &NcSession,
    dest_subpath: &str,
) -> Result<Option<(FolderDto, String)>, AppError> {
    let mounts = mounts(state, session).await?;
    let Some((m, rest)) = find(&mounts, dest_subpath) else {
        return Ok(None);
    };
    if m.is_folder && rest.is_empty() {
        return Err(AppError::forbidden(
            "A shared folder cannot be replaced by an upload",
        ));
    }
    let m = m.clone();
    side(state, session, Some(&m), &rest).await.map(Some)
}

/// `MOVE`/`COPY` whose source and destination are in different storages.
/// The kind of transfer and its `Overwrite` header (default `T`); read
/// before any await, as the request is not `Sync`.
fn transfer_of(req: &Request<Body>) -> Option<(crate::inplace::mount_transfer::Kind, bool)> {
    use crate::inplace::mount_transfer::Kind;
    let kind = match req.method().as_str() {
        "MOVE" => Kind::Move,
        "COPY" => Kind::Copy,
        _ => return None,
    };
    let overwrite = !req
        .headers()
        .get("overwrite")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("F"));
    Some((kind, overwrite))
}

async fn cross(
    state: &Arc<AppState>,
    session: &NcSession,
    what: Option<(crate::inplace::mount_transfer::Kind, bool)>,
    from: (Option<&Mount>, &str),
    to: (Option<&Mount>, &str),
) -> Result<Response<Body>, AppError> {
    use crate::inplace::mount_transfer::{Side, transfer};
    let Some((kind, overwrite)) = what else {
        return Err(AppError::bad_request("Unexpected Destination header"));
    };
    if to.0.is_some() && to.1.is_empty() {
        return Ok(refuse_transfer());
    }
    let (src_root, src_sub) = side(state, session, from.0, from.1).await?;
    let (dst_root, dst_sub) = side(state, session, to.0, to.1).await?;
    transfer(
        state,
        session.user.id,
        kind,
        Side {
            chroot: &src_root,
            subpath: &src_sub,
        },
        Side {
            chroot: &dst_root,
            subpath: &dst_sub,
        },
        overwrite,
    )
    .await
}

/// The chroot to serve a mount from: the shared folder itself, or a shared
/// file's parent with the file's own name as the subpath. The handlers
/// authorize every item they resolve against the caller, so a file mount's
/// parent being the chroot grants nothing beyond the file.
async fn mount_chroot(
    state: &Arc<AppState>,
    session: &NcSession,
    m: &Mount,
) -> Result<(FolderDto, Option<String>), AppError> {
    let not_found = || AppError::not_found("Resource not found");
    let caller = Subject::User(session.user.id);
    let apps = &state.applications;
    if m.is_folder {
        let folder = apps
            .folder_service
            .get_folder_with_perms(&m.resource_id.to_string(), caller)
            .await
            .map_err(|_| not_found())?;
        Ok((folder, None))
    } else {
        let file = apps
            .file_retrieval_service
            .get_file_with_perms(&m.resource_id.to_string(), caller)
            .await
            .map_err(|_| not_found())?;
        let parent = file.folder_id.clone().ok_or_else(not_found)?;
        let folder = apps
            .folder_service
            .get_folder(&parent)
            .await
            .map_err(|_| not_found())?;
        Ok((folder, Some(file.name.clone())))
    }
}

/// `DELETE` of a mount root: the recipient no longer sees the share. The
/// grant and the owner's data stay as they are.
pub(super) async fn hide(
    state: &AppState,
    session: &NcSession,
    m: &Mount,
) -> Result<Response<Body>, AppError> {
    let pool = pool(state)?;
    sqlx::query(
        "UPDATE inplace.nc_share_targets SET target = NULL, updated_at = now()
          WHERE recipient_id = $1 AND resource_type = $2 AND resource_id = $3",
    )
    .bind(session.user.id)
    .bind(if m.is_folder { "folder" } else { "file" })
    .bind(m.resource_id)
    .execute(&*pool)
    .await
    .map_err(db_error)?;
    let mut r = Response::new(Body::empty());
    *r.status_mut() = StatusCode::NO_CONTENT;
    Ok(r)
}

/// `MOVE` of a mount root: a new target in the caller's own tree. The
/// parent must be an own folder, and the name free.
async fn move_mount(
    state: &Arc<AppState>,
    session: &NcSession,
    mounts: &[Mount],
    m: &Mount,
    dest: &str,
) -> Result<Response<Body>, AppError> {
    let dest = dest.trim_matches('/');
    if dest.is_empty() || find(mounts, dest).is_some_and(|(o, _)| o.resource_id != m.resource_id) {
        return Ok(refuse_transfer());
    }
    let chroot = session.require_chroot()?;
    let parent = parent_of(dest);
    if !parent.is_empty() {
        let internal = nc_to_internal_path(chroot, parent)?;
        match nc_resolve_or_fallback(state, &internal, chroot.drive_id).await {
            Some(
                crate::infrastructure::services::path_resolver_service::ResolvedResource::Folder(_),
            ) => {}
            _ => return Err(AppError::conflict("Parent folder does not exist")),
        }
    }
    let pool = pool(state)?;
    let target = format!("/{dest}");
    let existed = own_exists(state, chroot, dest).await?
        || mounts
            .iter()
            .any(|o| o.target == target && o.resource_id != m.resource_id);
    if existed {
        return Err(AppError::precondition_failed("Destination exists"));
    }
    sqlx::query(
        "UPDATE inplace.nc_share_targets SET target = $4, updated_at = now()
          WHERE recipient_id = $1 AND resource_type = $2 AND resource_id = $3",
    )
    .bind(session.user.id)
    .bind(if m.is_folder { "folder" } else { "file" })
    .bind(m.resource_id)
    .bind(&target)
    .execute(&*pool)
    .await
    .map_err(db_error)?;
    let mut r = Response::new(Body::empty());
    *r.status_mut() = StatusCode::CREATED;
    Ok(r)
}

// ─── mapping answers back ────────────────────────────────────────────────

/// One literal replacement in an answer body; `once` rules apply to their
/// first occurrence only.
struct Rule {
    from: Vec<u8>,
    to: Vec<u8>,
    once: bool,
}

/// `nc:share-attributes` below a share: the share's list
/// (`crate::inplace::share_attributes`), where upstream writes `[]`.
fn attributes_rule(stored: Option<&crate::inplace::share_attributes::Stored>) -> Option<Rule> {
    let list = crate::inplace::share_attributes::prop(stored);
    (list != "[]").then(|| {
        rule(
            "<nc:share-attributes>[]</nc:share-attributes>",
            format!(
                "<nc:share-attributes>{}</nc:share-attributes>",
                crate::inplace::dav::xml::escape(&list)
            ),
            false,
        )
    })
}

fn rule(from: impl Into<Vec<u8>>, to: impl Into<Vec<u8>>, once: bool) -> Rule {
    Rule {
        from: from.into(),
        to: to.into(),
        once,
    }
}

/// `oc:owner-id` of the caller's own items is written by upstream as the
/// stored (lowercase) username; Nextcloud answers with the uid as it was
/// spelled (`Alice`), which the session's URL user carries.
pub struct OwnerIdFix(Option<Rule>);

pub fn owner_id_fix(session: &NcSession) -> OwnerIdFix {
    let uid = session
        .raw_username
        .split_once('~')
        .map_or(session.raw_username.as_str(), |(u, _)| u);
    let username: &str = &session.user.username;
    OwnerIdFix((uid != username && !username.is_empty()).then(|| {
        rule(
            format!(
                "<oc:owner-id>{}</oc:owner-id>",
                crate::inplace::dav::xml::escape(username)
            ),
            format!(
                "<oc:owner-id>{}</oc:owner-id>",
                crate::inplace::dav::xml::escape(uid)
            ),
            false,
        )
    }))
}

impl OwnerIdFix {
    pub fn map(self, r: Response<Body>) -> Response<Body> {
        match self.0 {
            Some(rule) => rewrite(r, vec![rule]),
            None => r,
        }
    }
}

/// `username` is the stored name upstream writes as `oc:owner-id`; `at_root`
/// says that the mount itself is the first item of the answer.
fn rules_for(url_user: &str, username: &str, m: &Mount, at_root: bool) -> Vec<Rule> {
    let inner_root = nc_collection_href(url_user, "");
    let mut rules = Vec::new();
    if m.is_folder {
        let outer_root = nc_collection_href(url_user, m.subpath());
        rules.push(rule(
            format!("<d:href>{inner_root}"),
            format!("<d:href>{outer_root}"),
            false,
        ));
    } else {
        let inner = nc_href(url_user, &m.name);
        let outer = nc_href(url_user, m.subpath());
        rules.push(rule(
            format!("<d:href>{inner}</d:href>"),
            format!("<d:href>{outer}</d:href>"),
            false,
        ));
    }
    let esc = |s: &str| crate::inplace::dav::xml::escape(s);
    if at_root {
        rules.push(rule(
            "<nc:is-mount-root>false</nc:is-mount-root>",
            "<nc:is-mount-root>true</nc:is-mount-root>",
            true,
        ));
        let upstream = if m.is_folder { "RGDNVCK" } else { "RGDNVW" };
        rules.push(rule(
            format!("<oc:permissions>{upstream}</oc:permissions>"),
            format!(
                "<oc:permissions>{}</oc:permissions>",
                m.permissions(m.is_folder, true)
            ),
            true,
        ));
    }
    rules.push(rule(
        "<oc:permissions>RGDNVCK</oc:permissions>",
        format!(
            "<oc:permissions>{}</oc:permissions>",
            m.permissions(true, false)
        ),
        false,
    ));
    rules.push(rule(
        "<oc:permissions>RGDNVW</oc:permissions>",
        format!(
            "<oc:permissions>{}</oc:permissions>",
            m.permissions(false, false)
        ),
        false,
    ));
    rules.push(rule(
        "<nc:mount-type></nc:mount-type>",
        "<nc:mount-type>shared</nc:mount-type>",
        false,
    ));
    // Upstream's folder listing writes the URL user as owner-id, its
    // single-item answers the stored username: map both.
    let mut forms = vec![url_user];
    if username != url_user {
        forms.push(username);
    }
    for who in forms {
        {
            rules.push(rule(
                format!("<oc:owner-id>{}</oc:owner-id>", esc(who)),
                format!("<oc:owner-id>{}</oc:owner-id>", esc(&m.owner_uid)),
                false,
            ));
        }
    }
    let own_display = crate::inplace::nc_profile::display_name_for(url_user);
    let owner_display = crate::inplace::nc_profile::display_name_for(&m.owner_uid);
    rules.push(rule(
        format!(
            "<oc:owner-display-name>{}</oc:owner-display-name>",
            esc(&own_display)
        ),
        format!(
            "<oc:owner-display-name>{}</oc:owner-display-name>",
            esc(&owner_display)
        ),
        false,
    ));
    rules.push(rule(
        "<ocs:share-permissions>27</ocs:share-permissions>",
        format!(
            "<ocs:share-permissions>{}</ocs:share-permissions>",
            m.share_bits(false)
        ),
        false,
    ));
    rules.push(rule(
        "<ocs:share-permissions>31</ocs:share-permissions>",
        format!(
            "<ocs:share-permissions>{}</ocs:share-permissions>",
            m.share_bits(true)
        ),
        false,
    ));
    rules
}

impl Inside {
    /// Map an answer from inside the mount: multistatus bodies get their
    /// hrefs and share props rewritten, as a stream.
    pub fn map(self, r: Response<Body>) -> Response<Body> {
        rewrite(r, self.rules)
    }
}

/// Whether `path` lies strictly below `folder` (both without slashes at
/// the ends; `""` is the root).
fn is_below(path: &str, folder: &str) -> bool {
    folder.is_empty() && !path.is_empty()
        || path
            .strip_prefix(folder)
            .is_some_and(|rest| rest.starts_with('/'))
}

impl Listing {
    /// Append the mounts' own entries to a folder listing, and fold the
    /// ETags of the mounts below each listed folder into its ETag, so a
    /// change inside a share changes every ancestor the recipient sees
    /// (the desktop client looks no deeper than an unchanged ETag).
    pub async fn append(self, state: &Arc<AppState>, r: Response<Body>) -> Response<Body> {
        if r.status() != StatusCode::MULTI_STATUS {
            return r;
        }
        let mut entries = Vec::new();
        for m in &self.entries {
            if let Some(e) = mount_entry(state, &self.session, m).await {
                entries.extend_from_slice(&e);
            }
        }
        let mut etags = Vec::new();
        for m in &self.below {
            if let Ok((chroot, file)) = mount_chroot(state, &self.session, m).await {
                let etag = match file {
                    None => chroot.etag,
                    Some(_) => match state
                        .applications
                        .file_retrieval_service
                        .get_file_with_perms(
                            &m.resource_id.to_string(),
                            Subject::User(self.session.user.id),
                        )
                        .await
                        .ok()
                        .map(|f| crate::inplace::nc_etags::keep_one(state, f))
                    {
                        // An imported file keeps the ETag it had in
                        // Nextcloud, here too, or recipients reload it.
                        Some(f) => f.await.etag,
                        None => String::new(),
                    },
                };
                etags.push((m.subpath().to_owned(), etag));
            }
        }
        let r = if entries.is_empty() {
            r
        } else {
            let mut close = entries;
            close.extend_from_slice(b"</d:multistatus>");
            rewrite(r, vec![rule("</d:multistatus>", close, true)])
        };
        if etags.is_empty() {
            return r;
        }
        let root = nc_collection_href(&self.session.raw_username, "");
        let folder = Folder { root, etags };
        crate::inplace::multistatus::map_responses(r, move |block| folder.fold(block))
    }
}

/// Append rendered `<d:response>`s to a multistatus (remote mounts in a
/// listing, `federation::mount`).
pub(crate) fn append_entries(r: Response<Body>, entries: Vec<u8>) -> Response<Body> {
    if entries.is_empty() || r.status() != StatusCode::MULTI_STATUS {
        return r;
    }
    let mut close = entries;
    close.extend_from_slice(b"</d:multistatus>");
    rewrite(r, vec![rule("</d:multistatus>", close, true)])
}

/// Fold the ETags of mounts below a listing (`(subpath, etag)`) into
/// their ancestors' ETags, as [`Listing::append`] does for share mounts.
pub(crate) fn fold_etags(
    r: Response<Body>,
    root: String,
    etags: Vec<(String, String)>,
) -> Response<Body> {
    if etags.is_empty() || r.status() != StatusCode::MULTI_STATUS {
        return r;
    }
    let folder = Folder { root, etags };
    crate::inplace::multistatus::map_responses(r, move |block| folder.fold(block))
}

/// The ETags of the mounts below a listing, keyed by target subpath.
struct Folder {
    /// `{base}/remote.php/dav/files/{user}/`, encoded as hrefs are.
    root: String,
    etags: Vec<(String, String)>,
}

impl Folder {
    /// Rewrite one `<d:response>`: when its href is an ancestor of mounts,
    /// its `d:getetag` becomes the folder's own ETag with a digest of
    /// theirs appended. Stable while nothing changes, new when any does.
    fn fold(&self, block: Vec<u8>) -> Vec<u8> {
        let Ok(text) = std::str::from_utf8(&block) else {
            return block;
        };
        let Some(href) = between(text, "<d:href>", "</d:href>") else {
            return block;
        };
        let Some(rel) = href.strip_prefix(self.root.trim_end_matches('/')) else {
            return block;
        };
        let Ok(rel) = urlencoding::decode(rel) else {
            return block;
        };
        let rel = rel.trim_matches('/');
        let mut hasher = blake3::Hasher::new();
        let mut any = false;
        for (path, etag) in &self.etags {
            if is_below(path, rel) {
                hasher.update(path.as_bytes());
                hasher.update(b"\0");
                hasher.update(etag.as_bytes());
                hasher.update(b"\0");
                any = true;
            }
        }
        if !any {
            return block;
        }
        let digest = hasher.finalize().to_hex();
        let (open, close) = ("<d:getetag>&quot;", "&quot;</d:getetag>");
        let Some(start) = text.find(open).map(|i| i + open.len()) else {
            return block;
        };
        let Some(len) = text[start..].find(close) else {
            return block;
        };
        let mut out = String::with_capacity(text.len() + 20);
        out.push_str(&text[..start + len]);
        out.push('-');
        out.push_str(&digest[..16]);
        out.push_str(&text[start + len..]);
        out.into_bytes()
    }
}

fn between<'a>(text: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let start = text.find(open)? + open.len();
    let len = text[start..].find(close)?;
    Some(&text[start..start + len])
}

/// A mount root's own `<d:response>`, as a `Depth: 0` PROPFIND inside it
/// answers it, mapped. `None` when the share is no longer readable.
async fn mount_entry(
    state: &Arc<AppState>,
    session: &SharedNcSession,
    m: &Mount,
) -> Option<Vec<u8>> {
    let (chroot, file) = mount_chroot(state, session, m).await.ok()?;
    let inner = SharedNcSession::from_arc(Arc::new(NcSession {
        user: session.user.clone(),
        raw_username: session.raw_username.clone(),
        chroot: Some(Arc::new(chroot)),
    }));
    let req = Request::builder()
        .method("PROPFIND")
        .header("depth", "0")
        .body(Body::empty())
        .ok()?;
    let r = Box::pin(
        crate::interfaces::nextcloud::webdav_handler::handle_nc_webdav_own(
            state.clone(),
            req,
            inner,
            file.unwrap_or_default(),
        ),
    )
    .await
    .ok()?;
    let mut rules = rules_for(&session.raw_username, &session.user.username, m, true);
    let attributes = crate::inplace::share_attributes::load_one(state, m.grant_id).await;
    rules.extend(attributes_rule(attributes.as_ref()));
    let r = rewrite(r, rules);
    let body = axum::body::to_bytes(r.into_body(), 1 << 20).await.ok()?;
    let start = crate::inplace::multistatus::find_bytes(&body, b"<d:response>")?;
    let end = crate::inplace::multistatus::find_bytes(&body, b"</d:multistatus>")?;
    Some(body[start..end].to_vec())
}

/// Apply `rules` to a body as it streams. Only XML answers are touched.
fn rewrite(r: Response<Body>, rules: Vec<Rule>) -> Response<Body> {
    let is_xml = r
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("xml"));
    if !is_xml || rules.is_empty() {
        return r;
    }
    let (mut parts, body) = r.into_parts();
    parts.headers.remove(header::CONTENT_LENGTH);
    let keep = rules.iter().map(|r| r.from.len()).max().unwrap_or(1) - 1;
    let mut state = Rewriter {
        rules,
        carry: Vec::new(),
        keep,
    };
    let mut stream = body.into_data_stream();
    let out = async_stream::stream! {
        while let Some(chunk) = stream.next().await {
            match chunk {
                Ok(c) => {
                    let out = state.push(&c, false);
                    if !out.is_empty() {
                        yield Ok::<Bytes, axum::Error>(Bytes::from(out));
                    }
                }
                Err(e) => {
                    yield Err(e);
                    return;
                }
            }
        }
        let out = state.push(&[], true);
        if !out.is_empty() {
            yield Ok(Bytes::from(out));
        }
    };
    Response::from_parts(parts, Body::from_stream(out))
}

struct Rewriter {
    rules: Vec<Rule>,
    carry: Vec<u8>,
    keep: usize,
}

impl Rewriter {
    /// Feed `chunk`; returns what can be emitted. Up to `keep` bytes that
    /// could start a match are held back until the next chunk or `end`.
    fn push(&mut self, chunk: &[u8], end: bool) -> Vec<u8> {
        let mut buf = std::mem::take(&mut self.carry);
        buf.extend_from_slice(chunk);
        let mut out = Vec::with_capacity(buf.len());
        let mut i = 0;
        let limit = if end {
            buf.len()
        } else {
            buf.len().saturating_sub(self.keep)
        };
        while i < limit {
            if buf[i] == b'<' {
                let hit = self
                    .rules
                    .iter()
                    .position(|r| !r.from.is_empty() && buf[i..].starts_with(&r.from));
                if let Some(k) = hit {
                    out.extend_from_slice(&self.rules[k].to);
                    i += self.rules[k].from.len();
                    if self.rules[k].once {
                        self.rules[k].from.clear();
                    }
                    continue;
                }
            }
            out.push(buf[i]);
            i += 1;
        }
        self.carry = buf[i..].to_vec();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mount(target: &str, is_folder: bool, bits: i64) -> Mount {
        Mount {
            target: target.into(),
            is_folder,
            resource_id: Uuid::nil(),
            name: "ShareMe".into(),
            owner_uid: "bob".into(),
            bits,
            resharable: false,
            grant_id: Uuid::nil(),
            stime: 0,
            group_name: None,
            owner_id: Uuid::nil(),
            granted_by: Uuid::nil(),
        }
    }

    #[test]
    fn longest_target_wins_and_rest_is_relative() {
        let ms = vec![mount("/A", true, 1), mount("/A/B", true, 1)];
        let (m, rest) = find(&ms, "A/B/c.txt").unwrap();
        assert_eq!((m.target.as_str(), rest.as_str()), ("/A/B", "c.txt"));
        let (m, rest) = find(&ms, "/A/").unwrap();
        assert_eq!((m.target.as_str(), rest.as_str()), ("/A", ""));
        assert!(find(&ms, "AB").is_none());
        assert!(find(&ms, "").is_none());
    }

    #[test]
    fn permissions_follow_the_reference() {
        // Measured: a read-only folder share is SGDN at its root, SG inside.
        let ro = mount("/S", true, 1);
        assert_eq!(ro.permissions(true, true), "SGDN");
        assert_eq!(ro.permissions(true, false), "SG");
        assert_eq!(ro.permissions(false, false), "SG");
        let rw = mount("/S", true, 15);
        assert_eq!(rw.permissions(true, true), "SGDNVCK");
        assert_eq!(rw.permissions(false, false), "SGDNVW");
        let again = Mount {
            resharable: true,
            ..rw
        };
        assert_eq!(again.permissions(true, true), "SRGDNVCK");
        assert_eq!(again.permissions(false, false), "SRGDNVW");
        assert_eq!((again.share_bits(true), again.share_bits(false)), (31, 19));
    }

    #[test]
    fn clashes_number_before_the_extension() {
        assert_eq!(split_ext("report.pdf", false), ("report", ".pdf"));
        assert_eq!(split_ext("v1.2", true), ("v1.2", ""));
        assert_eq!(split_ext(".hidden", false), (".hidden", ""));
    }

    #[test]
    fn rewriter_handles_matches_split_across_chunks() {
        let mut w = Rewriter {
            rules: vec![rule("<a>x</a>", "<a>yy</a>", false), rule("<b/>", "", true)],
            carry: Vec::new(),
            keep: 7,
        };
        let mut out = w.push(b"1<a>", false);
        out.extend(w.push(b"x</a><b/><b/><a", false));
        out.extend(w.push(b">x</a>", false));
        out.extend(w.push(b"", true));
        assert_eq!(String::from_utf8(out).unwrap(), "1<a>yy</a><b/><a>yy</a>");
    }

    #[test]
    fn mount_etags_fold_into_every_ancestor_only() {
        let f = Folder {
            root: "/remote.php/dav/files/Alice/".into(),
            etags: vec![("Work/Shared".into(), "e1".into())],
        };
        let resp = |href: &str| {
            format!("<d:response><d:href>{href}</d:href><d:getetag>&quot;own&quot;</d:getetag></d:response>")
                .into_bytes()
        };
        let root = String::from_utf8(f.fold(resp("/remote.php/dav/files/Alice/"))).unwrap();
        let work = String::from_utf8(f.fold(resp("/remote.php/dav/files/Alice/Work/"))).unwrap();
        assert!(root.contains("&quot;own-"), "{root}");
        assert_eq!(
            between(&root, "own-", "&quot;"),
            between(&work, "own-", "&quot;")
        );
        let other = resp("/remote.php/dav/files/Alice/Other/");
        assert_eq!(f.fold(other.clone()), other);
        // The mount root itself keeps its own (the owner's) ETag.
        let mount = resp("/remote.php/dav/files/Alice/Work/Shared/");
        assert_eq!(f.fold(mount.clone()), mount);
        let changed = Folder {
            root: f.root.clone(),
            etags: vec![("Work/Shared".into(), "e2".into())],
        };
        let root2 = String::from_utf8(changed.fold(resp("/remote.php/dav/files/Alice/"))).unwrap();
        assert_ne!(root, root2);
    }

    #[test]
    fn hrefs_map_into_the_callers_tree() {
        let m = mount("/Work/Shared (2)", true, 1);
        // Upstream writes the stored username ("alice") as owner-id, not the
        // URL's uid; the rule matched the uid before and never fired for a
        // recipient whose uid has capitals.
        let rules = rules_for("Alice", "alice", &m, true);
        let mut w = Rewriter {
            keep: rules.iter().map(|r| r.from.len()).max().unwrap() - 1,
            rules,
            carry: Vec::new(),
        };
        let out = w.push(
            b"<d:href>/remote.php/dav/files/Alice/</d:href><oc:owner-id>alice</oc:owner-id>              <d:href>/remote.php/dav/files/Alice/in.txt</d:href>",
            true,
        );
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("<d:href>/remote.php/dav/files/Alice/Work/Shared%20(2)/</d:href>"));
        assert!(
            out.contains("<d:href>/remote.php/dav/files/Alice/Work/Shared%20(2)/in.txt</d:href>")
        );
        assert!(out.contains("<oc:owner-id>bob</oc:owner-id>"));
    }
}
