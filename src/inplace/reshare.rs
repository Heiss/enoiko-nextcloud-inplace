//! Resharing: a recipient passes a shared item on
//! ([decision](../../inplace/docs/decisions/nc-resharing-and-link-uploads.md)).
//!
//! On Nextcloud the share bit (16) is independent of the others. Upstream's
//! roles have it in `Owner` only, together with deleting and managing, so
//! the layer keeps it beside the grant (`inplace.nc_resharable`).
//!
//! [`require`] is the one gate. It lets a caller without
//! `Permission::Share` through when they hold a grant with the share bit on
//! the item or a folder above it, and then only
//!
//! * for a role no stronger than one they hold with that bit,
//! * for a user, a group or a public link, and
//! * where it does not replace a grant that someone else made: a recipient
//!   has one grant per item, and writing it again would take it over.
//!
//! What happens to reshares when the right ends is in the schema (step 208).

use sqlx::PgPool;
use uuid::Uuid;

use super::grant_rights;
use super::shares::role_for;
use crate::application::dtos::grant_dto::SubjectInputDto;
use crate::application::ports::authorization_ports::AuthorizationEngine;
use crate::common::errors::{DomainError, ErrorKind};
use crate::domain::services::authorization::{Permission, Resource, Role, Subject};
use crate::infrastructure::services::pg_acl_engine::PgAclEngine;

/// What a caller wants to hand out.
#[derive(Debug, Clone, Copy)]
pub enum Give {
    /// A role for a user or group.
    Role(Subject, Role),
    /// A public link that can do what this role can (`link_rights`).
    Link(Role),
    /// These bits, to somebody or through a link.
    Bits(i64),
    /// Something only `Permission::Share` allows.
    Other,
}

impl Give {
    /// Seam (`grant_handler::create_grant`): an invitation by email and a
    /// grant for a link's token stay with whoever has `Permission::Share`.
    pub fn from_input(subject: &SubjectInputDto, role: Role) -> Self {
        match subject {
            SubjectInputDto::User { id } => Self::Role(Subject::User(*id), role),
            SubjectInputDto::Group { id } => Self::Role(Subject::Group(*id), role),
            _ => Self::Other,
        }
    }

    /// Seam (`grant_handler::set_role`).
    pub fn role(subject: Subject, role: Role) -> Self {
        match subject {
            Subject::User(_) | Subject::Group(_) => Self::Role(subject, role),
            _ => Self::Other,
        }
    }
}

/// Whether `held` includes everything `asked` allows.
pub fn covers(held: Role, asked: Role) -> bool {
    asked.expand().iter().all(|p| held.expand().contains(p))
}

fn db(e: sqlx::Error) -> DomainError {
    DomainError::internal_error("Reshare", e.to_string())
}

/// What a caller holds with the right to pass it on.
#[derive(Debug, Clone, Copy)]
pub struct Held {
    pub role: Role,
    /// Nextcloud's bits, which may be fewer or more than the role's.
    pub bits: i64,
}

impl Held {
    pub const OWNER: Self = Self {
        role: Role::Owner,
        bits: 15,
    };

    pub fn covers(self, role: Role) -> bool {
        covers(self.role, role) && self.allows(grant_rights::of_role(role))
    }

    fn allows(self, bits: i64) -> bool {
        // The right to pass it on is what it is held with.
        bits & !16 & !self.bits == 0
    }
}

/// What `caller` holds on `resource` with the right to pass it on.
pub async fn held(
    pool: &PgPool,
    caller: Uuid,
    resource: Resource,
) -> Result<Vec<Held>, DomainError> {
    if !matches!(resource, Resource::File(_) | Resource::Folder(_)) {
        return Ok(Vec::new());
    }
    let rows: Vec<(String, i32)> =
        sqlx::query_as("SELECT role::text, bits FROM inplace.nc_reshare_rights($1, $2, $3)")
            .bind(caller)
            .bind(resource.type_str())
            .bind(resource.id())
            .fetch_all(pool)
            .await
            .map_err(db)?;
    Ok(rows
        .iter()
        .filter_map(|(role, bits)| {
            Some(Held {
                role: Role::parse(role)?,
                bits: (*bits).into(),
            })
        })
        .collect())
}

/// Seam (`grant_handler`, `ShareService`): in place of requiring
/// `Permission::Share` where a user, group or link gets access.
pub async fn require(
    engine: &PgAclEngine,
    caller: Uuid,
    resource: Resource,
    give: Give,
) -> Result<(), DomainError> {
    let who = Subject::User(caller);
    if engine.check(who, Permission::Share, resource).await? {
        return Ok(());
    }
    let pool = engine.pool();
    let held = match give {
        Give::Other => Vec::new(),
        _ => held(pool, caller, resource).await?,
    };
    if held.is_empty() {
        // The ordinary refusal, with its audit line.
        return engine.require(who, Permission::Share, resource).await;
    }
    let (subject, role) = match give {
        Give::Role(subject, role) => (Some(subject), role),
        Give::Link(role) => (None, role),
        Give::Bits(bits) => (None, role_for(bits).into()),
        Give::Other => (None, Role::Owner),
    };
    let enough = match give {
        Give::Bits(bits) => held.iter().any(|h| h.allows(bits)),
        _ => held.iter().any(|h| h.covers(role)),
    };
    let reason = if !enough {
        "more_than_own"
    } else if let Some(s) = subject
        && taken(pool, caller, resource, s).await?
    {
        "made_by_someone_else"
    } else {
        return Ok(());
    };
    tracing::info!(
        target: "audit",
        event = "nc_reshare.rejected",
        reason,
        caller_id = %caller,
        resource_type = resource.type_str(),
        resource_id = %resource.id(),
        subject_type = subject.map(|s| s.type_str()),
        subject_id = subject.map(|s| s.id().to_string()),
        role = role.as_str(),
        "👮🏻‍♂️ reshare refused",
    );
    Err(DomainError::new(
        ErrorKind::AccessDenied,
        "Share",
        if reason == "more_than_own" {
            "You cannot share this with more permission than you have yourself."
        } else {
            "This is shared with them already."
        },
    ))
}

/// Whether `subject` owns the item or has a grant on it from someone else.
async fn taken(
    pool: &PgPool,
    caller: Uuid,
    resource: Resource,
    subject: Subject,
) -> Result<bool, DomainError> {
    sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM storage.role_grants
              WHERE subject_type::text = $1 AND subject_id = $2
                AND resource_type::text = $3 AND resource_id = $4 AND granted_by <> $5)
             OR EXISTS (
             SELECT 1 FROM storage.drives d
              WHERE $1 = 'user' AND d.default_for_user = $2
                AND d.id = CASE WHEN $3 = 'folder'
                    THEN (SELECT drive_id FROM storage.folders WHERE id = $4)
                    ELSE (SELECT drive_id FROM storage.files WHERE id = $4) END)",
    )
    .bind(subject.type_str())
    .bind(subject.id())
    .bind(resource.type_str())
    .bind(resource.id())
    .bind(caller)
    .fetch_one(pool)
    .await
    .map_err(db)
}

/// Give the grant `id` the share bit, or take it. Whoever changes the grant
/// has been authorized for that.
pub async fn allow(pool: &PgPool, id: Uuid, on: bool) -> Result<(), DomainError> {
    let sql = if on {
        "INSERT INTO inplace.nc_resharable (grant_id) VALUES ($1) ON CONFLICT DO NOTHING"
    } else {
        "DELETE FROM inplace.nc_resharable WHERE grant_id = $1"
    };
    sqlx::query(sql).bind(id).execute(pool).await.map_err(db)?;
    Ok(())
}

/// Which of the grants `ids` have the share bit.
pub async fn allowed(pool: &PgPool, ids: &[Uuid]) -> Result<Vec<Uuid>, DomainError> {
    sqlx::query_scalar("SELECT grant_id FROM inplace.nc_resharable WHERE grant_id = ANY($1)")
        .bind(ids)
        .fetch_all(pool)
        .await
        .map_err(db)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Nobody hands out more than they hold: the order the gate relies on.
    #[test]
    fn a_role_covers_only_what_it_allows() {
        assert!(covers(Role::Viewer, Role::Viewer));
        assert!(!covers(Role::Viewer, Role::Contributor));
        assert!(!covers(Role::Contributor, Role::Editor));
        assert!(covers(Role::Editor, Role::Contributor));
        for held in [
            Role::Viewer,
            Role::Contributor,
            Role::Commenter,
            Role::Editor,
        ] {
            assert!(!covers(held, Role::Owner));
        }
    }

    // A token's or a mail address's grant is not a reshare: it could be a
    // link that writes, or an account made on the way.
    #[test]
    fn only_users_and_groups_can_be_reshared_with() {
        let id = Uuid::nil();
        assert!(matches!(
            Give::from_input(&SubjectInputDto::Token { id }, Role::Viewer),
            Give::Other
        ));
        assert!(matches!(
            Give::role(Subject::Token(id), Role::Viewer),
            Give::Other
        ));
    }
}
