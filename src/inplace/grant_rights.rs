//! What a share with a person or group allows, to the bit, as on Nextcloud
//! ([decision](../../inplace/docs/decisions/nc-share-rights.md)).
//!
//! Upstream gives a role. Its editor adds and changes but does not delete,
//! which on Nextcloud is what sharing a folder with somebody usually
//! includes, and there is no role for "change, but add nothing". A share
//! made through the Nextcloud API therefore keeps the bits it was made with
//! beside its grant (`inplace.nc_grant_rights`, layer schema step 215), and
//! the engine asks here before it asks the roles: [`decide`]. A grant
//! without a row is its role, as upstream has it. Giving a grant another role
//! drops the row.
//!
//! Two things are not in the bits but follow from them, as measured:
//!
//! * the right to delete is for what is *in* the shared folder. The folder
//!   itself is its owner's ([`confirm`]), and so is what lies in the trash;
//! * who may not delete may not move things elsewhere either ([`may_leave`]).

use std::collections::HashMap;

use sqlx::PgPool;
use uuid::Uuid;

use super::link_rights::{CREATE, DELETE, READ, UPDATE};
use crate::application::ports::authorization_ports::AuthorizationEngine;
use crate::common::errors::DomainError;
use crate::domain::services::authorization::{Permission, Resource, Role, Subject};
use crate::infrastructure::services::pg_acl_engine::PgAclEngine;

/// The right to share on, which is kept by [`super::reshare`].
const SHARE: i64 = 16;
const ALL: i64 = 31;

fn db(e: sqlx::Error) -> DomainError {
    DomainError::internal_error("GrantRights", e.to_string())
}

/// The bits a role stands for, without the right to share on.
pub fn of_role(role: Role) -> i64 {
    role.expand().iter().filter_map(|p| bit(*p)).sum::<i64>() | READ
}

fn bit(p: Permission) -> Option<i64> {
    match p {
        Permission::Update => Some(UPDATE),
        Permission::Create => Some(CREATE),
        Permission::Delete => Some(DELETE),
        _ => None,
    }
}

/// The bits the share API's `permissions` asks for, as measured on 35.0.4.
/// A new share can always be read; one that is there must keep that right.
pub fn asked(value: &str, is_folder: bool, new: bool) -> Result<i64, &'static str> {
    let bits = value.trim().parse::<i64>().unwrap_or(0);
    if !(0..=ALL).contains(&bits) {
        return Err("Valid permissions are required for sharing");
    }
    if !new && bits & READ == 0 {
        return Err("File share needs at least read permission.");
    }
    Ok(on_item(bits | READ, is_folder))
}

/// Adding and deleting mean something in a folder only.
pub fn on_item(bits: i64, is_folder: bool) -> i64 {
    if is_folder {
        bits
    } else {
        bits & !(CREATE | DELETE)
    }
}

/// Nextcloud's `oc:permissions` letters for an item of a share. `root` is
/// the shared item itself, which its recipient may take out of their tree
/// and rename there, whatever they may do inside.
pub fn letters(bits: i64, is_folder: bool, root: bool) -> String {
    let has = |b: i64| bits & b != 0;
    let mut s = String::from("S");
    for (on, l) in [
        (has(SHARE), "R"),
        (true, "G"),
        (has(DELETE) || root, "D"),
        (has(UPDATE) || root, "N"),
        (has(UPDATE), "V"),
        (has(CREATE) && is_folder, "CK"),
        (has(UPDATE) && !is_folder, "W"),
    ] {
        if on {
            s.push_str(l);
        }
    }
    s
}

/// The bits of the grants `ids`, those that have a row.
pub async fn load(pool: &PgPool, ids: &[Uuid]) -> Result<HashMap<Uuid, i64>, DomainError> {
    let rows: Vec<(Uuid, i32)> = sqlx::query_as(
        "SELECT grant_id, bits FROM inplace.nc_grant_rights WHERE grant_id = ANY($1)",
    )
    .bind(ids)
    .fetch_all(pool)
    .await
    .map_err(db)?;
    Ok(rows.into_iter().map(|(id, b)| (id, b.into())).collect())
}

/// Keep `bits` with the grant `id`. Also the importer's, which asks nobody;
/// everyone else has been authorized for as much ([`super::reshare`]).
pub async fn write(pool: &PgPool, id: Uuid, bits: i64) -> Result<(), DomainError> {
    sqlx::query(
        "INSERT INTO inplace.nc_grant_rights (grant_id, bits) VALUES ($1, $2)
         ON CONFLICT (grant_id) DO UPDATE SET bits = EXCLUDED.bits",
    )
    .bind(id)
    .bind(i32::try_from((bits | READ) & !SHARE & ALL).unwrap_or(1))
    .execute(pool)
    .await
    .map_err(db)?;
    Ok(())
}

/// [`write`], for a server that is running.
pub async fn change(engine: &PgAclEngine, id: Uuid, bits: i64) -> Result<(), DomainError> {
    write(engine.pool(), id, bits).await?;
    // What people were allowed is remembered for a while.
    engine.invalidate_cascade_grant_cache_all().await;
    Ok(())
}

/// Seam (`PgAclEngine::folder_cascade_grant_exists`,
/// `file_direct_grant_exists`): whether a grant on `resource`, or for a
/// folder on one above it, allows `permission`. `None` leaves the question to
/// upstream: for what the bits do not say, and in upstream's own tests, which
/// run without the layer's tables.
pub async fn decide(
    pool: &PgPool,
    subject_types: &[&str],
    subject_ids: &[Uuid],
    permission: Permission,
    resource: Resource,
) -> Result<Option<bool>, DomainError> {
    let Some(bit) = bit(permission) else {
        return Ok(None);
    };
    if !super::schema::is_ready() {
        return Ok(None);
    }
    grants(pool, subject_types, subject_ids, bit, resource)
        .await
        .map(Some)
}

/// Seam (`PgAclEngine::check_inner`), after a grant allowed `permission`.
/// The right to delete that bits give is for what is live in the shared
/// folder: neither for the folder itself nor for what is in its owner's trash.
pub async fn confirm(
    engine: &PgAclEngine,
    subject: Subject,
    permission: Permission,
    resource: Resource,
) -> Result<bool, DomainError> {
    if permission != Permission::Delete
        || !matches!(resource, Resource::Folder(_) | Resource::File(_))
        || !super::schema::is_ready()
    {
        return Ok(true);
    }
    let (types, ids) = engine.expand_subject_for_listing(subject).await?;
    sqlx::query_scalar(
        "WITH item AS (
             SELECT is_trashed AS gone, folder_id AS dir FROM storage.files
              WHERE $4 = 'file' AND id = $3
             UNION ALL
             SELECT is_trashed, id FROM storage.folders WHERE $4 = 'folder' AND id = $3
         )
         SELECT EXISTS (
             SELECT 1 FROM item i
               JOIN storage.role_grants g
                 ON g.subject_type = ANY($1) AND g.subject_id = ANY($2)
                AND (g.expires_at IS NULL OR g.expires_at > now())
               LEFT JOIN inplace.nc_grant_rights n ON n.grant_id = g.id
              WHERE ((g.resource_type = $4 AND g.resource_id = $3)
                  OR (g.resource_type = 'folder' AND EXISTS (
                         SELECT 1 FROM storage.folders shared, storage.folders d
                          WHERE shared.id = g.resource_id AND d.id = i.dir
                            AND shared.lpath @> d.lpath)))
                AND CASE WHEN n.grant_id IS NULL
                         THEN inplace.nc_role_bits(g.role) & 8 <> 0
                         ELSE n.bits & 8 <> 0 AND NOT i.gone AND g.resource_id <> $3 END)",
    )
    .bind(types)
    .bind(ids)
    .bind(resource.id())
    .bind(resource.type_str())
    .fetch_one(engine.pool())
    .await
    .map_err(db)
}

async fn grants(
    pool: &PgPool,
    subject_types: &[&str],
    subject_ids: &[Uuid],
    bit: i64,
    resource: Resource,
) -> Result<bool, DomainError> {
    let sql = match resource {
        Resource::Folder(_) => {
            "SELECT EXISTS (
                 SELECT 1 FROM storage.role_grants g
                   JOIN storage.folders gf ON gf.id = g.resource_id
                   LEFT JOIN inplace.nc_grant_rights n ON n.grant_id = g.id
                  WHERE g.subject_type = ANY($1) AND g.subject_id = ANY($2)
                    AND g.resource_type = 'folder'
                    AND (g.expires_at IS NULL OR g.expires_at > now())
                    AND gf.lpath @> (SELECT lpath FROM storage.folders WHERE id = $4)
                    AND COALESCE(n.bits, inplace.nc_role_bits(g.role)) & $3 <> 0)"
        }
        Resource::File(_) => {
            "SELECT EXISTS (
                 SELECT 1 FROM storage.role_grants g
                   LEFT JOIN inplace.nc_grant_rights n ON n.grant_id = g.id
                  WHERE g.subject_type = ANY($1) AND g.subject_id = ANY($2)
                    AND g.resource_type = 'file' AND g.resource_id = $4
                    AND (g.expires_at IS NULL OR g.expires_at > now())
                    AND COALESCE(n.bits, inplace.nc_role_bits(g.role)) & $3 <> 0)"
        }
        _ => return Ok(false),
    };
    sqlx::query_scalar(sql)
        .bind(subject_types)
        .bind(subject_ids)
        .bind(i32::try_from(bit).unwrap_or(0))
        .bind(resource.id())
        .fetch_one(pool)
        .await
        .map_err(db)
}

/// [`may_leave`] for the file `id`, which the caller has been found to see.
pub async fn file_may_leave(
    engine: &PgAclEngine,
    caller: Uuid,
    id: &str,
) -> Result<(), DomainError> {
    let id = Uuid::parse_str(id).map_err(|_| DomainError::not_found("File", id))?;
    may_leave(engine, caller, Resource::File(id)).await
}

/// Seam (upstream's two moves by id): whoever has an item through a share
/// with bits takes it out of its folder only if they may delete it there.
/// Upstream asks for the right to change it, which for its own grants stays
/// the rule.
pub async fn may_leave(
    engine: &PgAclEngine,
    caller: Uuid,
    resource: Resource,
) -> Result<(), DomainError> {
    let who = Subject::User(caller);
    if !super::schema::is_ready() || engine.check(who, Permission::Delete, resource).await? {
        return Ok(());
    }
    let limited: bool = sqlx::query_scalar("SELECT inplace.nc_has_rights($1, $2, $3)")
        .bind(caller)
        .bind(resource.type_str())
        .bind(resource.id())
        .fetch_one(engine.pool())
        .await
        .map_err(db)?;
    if limited {
        // The ordinary refusal, with its audit line.
        engine.require(who, Permission::Delete, resource).await
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Every row is an answer of the 35.0.4 reference: the shared folder, a
    // folder in it, a file in it, a shared file.
    #[test]
    fn letters_are_nextclouds() {
        for (bits, folder, sub, inner, file) in [
            (1, "SGDN", "SG", "SG", "SGDN"),
            (3, "SGDNV", "SGNV", "SGNVW", "SGDNVW"),
            (5, "SGDNCK", "SGCK", "SG", "SGDN"),
            (9, "SGDN", "SGD", "SGD", "SGDN"),
            (15, "SGDNVCK", "SGDNVCK", "SGDNVW", "SGDNVW"),
            (31, "SRGDNVCK", "SRGDNVCK", "SRGDNVW", "SRGDNVW"),
        ] {
            assert_eq!(letters(bits, true, true), folder, "{bits}");
            assert_eq!(letters(bits, true, false), sub, "{bits}");
            assert_eq!(letters(bits, false, false), inner, "{bits}");
            assert_eq!(letters(on_item(bits, false), false, true), file, "{bits}");
        }
    }

    #[test]
    fn permissions_are_read_as_nextcloud_reads_them() {
        for (sent, got) in [
            ("0", 1),
            ("2", 3),
            ("4", 5),
            ("8", 9),
            ("16", 17),
            ("abc", 1),
            ("31", 31),
        ] {
            assert_eq!(asked(sent, true, true), Ok(got), "{sent}");
        }
        assert_eq!(asked("31", false, true), Ok(19));
        for sent in ["32", "64", "-1"] {
            assert!(asked(sent, true, true).is_err());
        }
        for sent in ["0", "4", "8"] {
            assert!(asked(sent, true, false).is_err());
        }
        assert_eq!(asked("5", true, false), Ok(5));
    }

    // The schema's `nc_role_bits` says the same.
    #[test]
    fn upstreams_roles_in_bits() {
        assert_eq!(of_role(Role::Viewer), 1);
        assert_eq!(of_role(Role::Commenter), 1);
        assert_eq!(of_role(Role::Contributor), 5);
        assert_eq!(of_role(Role::Editor), 7);
        assert_eq!(of_role(Role::Owner), 15);
    }
}
