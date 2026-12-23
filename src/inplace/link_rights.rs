//! What a public link allows beyond reading, as on Nextcloud
//! ([decision](../../inplace/docs/decisions/nc-resharing-and-link-uploads.md)).
//!
//! Upstream's links are read-only: a visitor holds a viewer's grant and the
//! scope `files:ro`, and both stay so here. The rest is a number beside the
//! link (`inplace.nc_link_rights`, layer schema step 209), Nextcloud's
//! permission bits, which only `public.php/dav` ([`super::public_dav`])
//! acts on. A link without the read bit takes uploads and shows nothing: its
//! grant is taken off the folder, so no other way to the files opens it
//! either.
//!
//! [`change`] is the one way to set them. Whoever does needs, with the right
//! to share, as many bits ([`reshare::require`]).

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use utoipa::ToSchema;
use uuid::Uuid;

use super::reshare::{self, Give};
use crate::common::errors::DomainError;
use crate::domain::services::authorization::Resource;
use crate::infrastructure::services::pg_acl_engine::PgAclEngine;

pub const READ: i64 = 1;
pub const UPDATE: i64 = 2;
pub const CREATE: i64 = 4;
pub const DELETE: i64 = 8;
const SHARE: i64 = 16;
/// A link nobody said more about.
pub const READ_ONLY: i64 = READ | SHARE;
const ALL: i64 = 31;

/// What the owner of a link chooses for it in Enoiko's own pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LinkAccess {
    /// Look and download.
    Read,
    /// Also upload, change and delete.
    Edit,
    /// Only upload, without seeing what is there.
    Drop,
    /// Only upload, each visitor into a folder of their name.
    Request,
    /// Something in between that a Nextcloud client set.
    Custom,
}

impl LinkAccess {
    pub fn of(bits: i64, is_folder: bool, request: bool) -> Self {
        match bits & (READ | UPDATE | CREATE | DELETE) {
            READ => Self::Read,
            CREATE if request => Self::Request,
            CREATE => Self::Drop,
            15 => Self::Edit,
            3 if !is_folder => Self::Edit,
            _ => Self::Custom,
        }
    }

    /// The bits for it, if it can be chosen.
    pub fn bits(self, is_folder: bool) -> Option<i64> {
        match self {
            Self::Read => Some(READ_ONLY),
            Self::Edit if is_folder => Some(ALL),
            Self::Edit => Some(READ_ONLY | UPDATE),
            Self::Drop | Self::Request if is_folder => Some(CREATE),
            _ => None,
        }
    }
}

/// The bits the share API's `permissions` and `publicUpload` ask for, as
/// measured on 35.0.4; `None` when a request names neither.
pub fn asked(p: &HashMap<String, String>, is_folder: bool) -> Result<Option<i64>, &'static str> {
    let bits = match p.get("publicUpload").map(String::as_str) {
        Some("true" | "1") if !is_folder => {
            return Err("Public upload is only possible for publicly shared folders");
        }
        Some("true" | "1") => ALL,
        Some(_) => READ,
        None => match p.get("permissions") {
            Some(v) => v.trim().parse::<i64>().unwrap_or(0) & ALL,
            None => return Ok(None),
        },
    };
    let bits = if is_folder {
        bits
    } else {
        bits & !(CREATE | DELETE)
    };
    if bits & (READ | CREATE) == 0 {
        return Err("Share must at least have READ or CREATE permissions");
    }
    if bits & READ == 0 && bits & (UPDATE | DELETE) != 0 {
        return Err("Share must have READ permission if UPDATE or DELETE permission is set");
    }
    Ok(Some(if bits & READ != 0 { bits | SHARE } else { bits }))
}

fn db(e: sqlx::Error) -> DomainError {
    DomainError::internal_error("LinkRights", e.to_string())
}

/// The bits of the links `ids`, those that have a row.
pub async fn load(pool: &PgPool, ids: &[Uuid]) -> Result<HashMap<Uuid, i64>, DomainError> {
    let rows: Vec<(Uuid, i32)> = sqlx::query_as(
        "SELECT share_id, bits FROM inplace.nc_link_rights WHERE share_id = ANY($1)",
    )
    .bind(ids)
    .fetch_all(pool)
    .await
    .map_err(db)?;
    Ok(rows.into_iter().map(|(id, b)| (id, b.into())).collect())
}

pub async fn of(pool: &PgPool, id: Uuid) -> Result<i64, DomainError> {
    Ok(load(pool, &[id]).await?.remove(&id).unwrap_or(READ_ONLY))
}

/// Who made the link `id`, and of what.
pub async fn link_of(pool: &PgPool, id: Uuid) -> Option<(Uuid, Resource)> {
    let (by, kind, item): (Uuid, String, String) =
        sqlx::query_as("SELECT created_by, item_type, item_id FROM storage.shares WHERE id = $1")
            .bind(id)
            .fetch_optional(pool)
            .await
            .ok()??;
    let item = Uuid::parse_str(&item).ok()?;
    let resource = match kind.as_str() {
        "folder" => Resource::Folder(item),
        _ => Resource::File(item),
    };
    Some((by, resource))
}

/// Whether `caller` may make a link of `resource` with `bits`, or have one.
pub async fn require(
    engine: &PgAclEngine,
    caller: Uuid,
    resource: Resource,
    bits: i64,
) -> Result<(), DomainError> {
    reshare::require(engine, caller, resource, Give::Bits(bits)).await
}

/// Give the link `id` of `resource` the rights `bits`.
pub async fn change(
    engine: &PgAclEngine,
    caller: Uuid,
    id: Uuid,
    resource: Resource,
    bits: i64,
) -> Result<(), DomainError> {
    require(engine, caller, resource, bits).await?;
    if of(engine.pool(), id).await? == bits {
        return Ok(());
    }
    write(engine.pool(), id, bits).await?;
    // What visitors were allowed is remembered for a while.
    engine.invalidate_cascade_grant_cache_all().await;
    tracing::info!(
        target: "audit",
        event = "nc_link.rights_changed",
        caller_id = %caller,
        share_id = %id,
        resource_type = resource.type_str(),
        resource_id = %resource.id(),
        bits,
        "🔁 what a public link allows was changed",
    );
    Ok(())
}

/// Also the importer's, which asks nobody.
pub async fn write(pool: &PgPool, id: Uuid, bits: i64) -> Result<(), DomainError> {
    sqlx::query("SELECT inplace.nc_set_link_rights($1, $2)")
        .bind(id)
        .bind(i32::try_from(bits).unwrap_or(0))
        .execute(pool)
        .await
        .map_err(db)?;
    Ok(())
}

/// Whether the link `id` is a file request. It counts for a link that only
/// takes uploads, and is kept while the link has other rights.
pub async fn is_request(pool: &PgPool, id: Uuid) -> Result<bool, DomainError> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM inplace.nc_share_meta
                         WHERE share_id = $1 AND file_request)",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .map_err(db)
}

pub async fn set_request(pool: &PgPool, id: Uuid, on: bool) -> Result<(), DomainError> {
    sqlx::query(
        "INSERT INTO inplace.nc_share_meta (share_id, file_request) VALUES ($1, $2)
         ON CONFLICT (share_id) DO UPDATE SET file_request = EXCLUDED.file_request",
    )
    .bind(id)
    .bind(on)
    .execute(pool)
    .await
    .map(|_| ())
    .map_err(db)
}

/// Nextcloud's `oc:permissions` letters for an item behind a link.
pub fn letters(bits: i64, is_folder: bool) -> String {
    let mut s = String::new();
    for (bit, l) in [(SHARE, "R"), (READ, "G"), (DELETE, "D"), (UPDATE, "NV")] {
        if bits & bit != 0 {
            s.push_str(l);
        }
    }
    if is_folder && bits & CREATE != 0 {
        s.push_str("CK");
    }
    if !is_folder && bits & UPDATE != 0 {
        s.push('W');
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(q: &[(&str, &str)], is_folder: bool) -> Result<Option<i64>, &'static str> {
        let p = q.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect();
        asked(&p, is_folder)
    }

    // Every pair is an answer of the 35.0.4 reference.
    #[test]
    fn permissions_are_read_as_nextcloud_reads_them() {
        assert_eq!(ask(&[("label", "x")], true), Ok(None));
        for (sent, got) in [
            (1, 17),
            (3, 19),
            (4, 4),
            (5, 21),
            (7, 23),
            (9, 25),
            (15, 31),
            (20, 20),
            (31, 31),
        ] {
            let sent = sent.to_string();
            assert_eq!(
                ask(&[("permissions", &sent)], true),
                Ok(Some(got)),
                "{sent}"
            );
        }
        for sent in ["0", "2", "6", "8", "12", "14", "16", "32", "abc"] {
            assert!(ask(&[("permissions", sent)], true).is_err(), "{sent}");
        }
        for (sent, got) in [(1, 17), (5, 17), (3, 19), (15, 19), (31, 19)] {
            let sent = sent.to_string();
            assert_eq!(ask(&[("permissions", &sent)], false), Ok(Some(got)));
        }
        assert!(ask(&[("permissions", "4")], false).is_err());
        assert!(ask(&[("publicUpload", "true")], false).is_err());
        let both = [("permissions", "1"), ("publicUpload", "true")];
        assert_eq!(ask(&both, true), Ok(Some(31)));
        let both = [("permissions", "31"), ("publicUpload", "false")];
        assert_eq!(ask(&both, true), Ok(Some(17)));
    }

    #[test]
    fn letters_are_nextclouds() {
        assert_eq!(letters(17, true), "RG");
        assert_eq!(letters(31, true), "RGDNVCK");
        assert_eq!(letters(31, false), "RGDNVW");
        assert_eq!(letters(21, true), "RGCK");
        assert_eq!(letters(21, false), "RG");
        assert_eq!(letters(23, true), "RGNVCK");
        assert_eq!(letters(19, false), "RGNVW");
    }

    #[test]
    fn the_pages_choices_are_what_they_were_set_to() {
        use LinkAccess::*;
        for folder in [true, false] {
            for a in [Read, Edit, Drop, Request] {
                if let Some(b) = a.bits(folder) {
                    assert_eq!(LinkAccess::of(b, folder, a == Request), a);
                }
            }
        }
        assert_eq!(Drop.bits(false), None);
        assert_eq!(LinkAccess::of(21, true, true), Custom);
    }
}
