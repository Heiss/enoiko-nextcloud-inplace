//! One account: identity, credentials, and the order everything runs in.

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Utc};
use sqlx::PgPool;
use sqlx::types::Json;
use uuid::Uuid;

use super::report::Report;
use super::source::{Arg, Source};
use super::target::Target;
use super::{
    activity, comments, favorites, files, flow, oauth, phones, pim, profile, settings, two_factor,
};
use crate::application::ports::auth_ports::AppPasswordStoragePort;
use crate::application::ports::scope_ports::{Scope, ScopeSet};
use crate::domain::entities::app_password::{AppPassword, AppPasswordOrigin};
use crate::domain::entities::user::{FederationKind, User, UserRole};
use crate::domain::repositories::drive_repository::DriveRepository;
use crate::infrastructure::repositories::pg::transaction_utils::retry_on_deadlock;
use crate::inplace::federation::incoming::{self, Known};
use crate::inplace::shares::nextcloud_app_password_scopes;

/// An account as Nextcloud describes it.
pub struct NcAccount {
    pub uid: String,
    pub display_name: Option<String>,
    pub email: Option<String>,
    pub enabled: bool,
    pub admin: bool,
    pub quota: i64,
    password: Password,
    sso: Option<Sso>,
}

enum Password {
    Argon2(String),
    /// Only a format Enoiko cannot check.
    Unsupported,
    None,
}

struct Sso {
    /// `(issuer, subject)`, known once the account has signed in since
    /// user_oidc records them.
    identity: Option<(String, String)>,
}

/// Every account Nextcloud knows: local ones and those user_oidc created.
pub async fn uids(src: &Source) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = src
        .rows("SELECT uid FROM {users}", &[])
        .await?
        .iter()
        .map(|r| r.text("uid"))
        .collect();
    if src.has_table("user_oidc").await? {
        let known: HashSet<String> = out.iter().cloned().collect();
        out.extend(
            src.rows("SELECT user_id FROM {user_oidc}", &[])
                .await?
                .iter()
                .map(|r| r.text("user_id"))
                .filter(|u| !known.contains(u)),
        );
    }
    out.sort_by_key(|u| u.to_lowercase());
    Ok(out)
}

/// The imported accounts Enoiko still has.
pub async fn here(dst: &Target) -> Result<HashMap<String, Uuid>, String> {
    sqlx::query_as::<_, (String, Uuid)>(
        "SELECT i.nc_uid, i.user_id FROM inplace.nc_imports i
           JOIN auth.users u ON u.id = i.user_id WHERE i.state = 'done'",
    )
    .fetch_all(dst.pool.as_ref())
    .await
    .map(|rows| rows.into_iter().collect())
    .map_err(|e| format!("Enoiko database: {e}"))
}

/// The accounts that are imported, and whether each was used in Enoiko since:
/// then it may hold what Nextcloud does not have.
pub async fn done(dst: &Target) -> Result<BTreeMap<String, bool>, String> {
    // Imported app passwords arrive without a date of last use.
    sqlx::query_as::<_, (String, bool)>(
        "SELECT i.nc_uid,
                COALESCE(GREATEST(u.last_login_at, u.last_seen_at,
                    (SELECT MAX(p.last_used_at) FROM auth.app_passwords p WHERE p.user_id = u.id))
                  > i.finished_at, FALSE)
           FROM inplace.nc_imports i LEFT JOIN auth.users u ON u.id = i.user_id
          WHERE i.state = 'done'",
    )
    .fetch_all(dst.pool.as_ref())
    .await
    .map(|rows| rows.into_iter().collect())
    .map_err(|e| format!("Enoiko database: {e}"))
}

/// The part of one of Nextcloud's password hashes that verifies as it is:
/// `<version>|<PHC string>`, when that is Argon2.
pub fn argon2_phc(hash: &str) -> Option<&str> {
    let (_, phc) = hash.split_once('|')?;
    phc.starts_with("$argon2").then_some(phc)
}

pub async fn load(src: &Source, uid: &str) -> Result<NcAccount, String> {
    let local = src
        .rows(
            "SELECT displayname, password FROM {users} WHERE uid = ?",
            &[Arg::S(uid)],
        )
        .await?;
    let mut sso = None;
    let mut sso_name = None;
    if src.has_table("user_oidc").await?
        && let Some(row) = src
            .rows(
                "SELECT display_name FROM {user_oidc} WHERE user_id = ?",
                &[Arg::S(uid)],
            )
            .await?
            .first()
    {
        sso_name = row.opt("display_name");
        let identity = src
            .rows(
                // Nextcloud goes by a name in the token, so one subject can
                // have been in several accounts: the last one keeps it.
                "SELECT s.iss, s.sub FROM {user_oidc_sessions} s WHERE s.user_id = ? \
                 AND NOT EXISTS (SELECT 1 FROM {user_oidc_sessions} o \
                     WHERE o.iss = s.iss AND o.sub = s.sub AND o.user_id <> s.user_id \
                       AND o.id > s.id) \
                 ORDER BY s.created_at DESC, s.id DESC LIMIT 1",
                &[Arg::S(uid)],
            )
            .await?
            .first()
            .and_then(|r| Some((r.opt("iss")?, r.opt("sub")?)));
        sso = Some(Sso { identity });
    }
    if local.is_empty() && sso.is_none() {
        return Err(format!("Nextcloud has no account '{uid}'"));
    }
    let hash = local.first().and_then(|r| r.opt("password"));
    let password = match hash.as_deref() {
        None => Password::None,
        Some(h) => argon2_phc(h).map_or(Password::Unsupported, |p| Password::Argon2(p.to_owned())),
    };
    let quota = match src.preference(uid, "files", "quota").await? {
        Some(q) if q != "default" => q,
        _ => src
            .app_config("files", "default_quota")
            .await?
            .unwrap_or_else(|| "none".into()),
    };
    let admin = !src
        .rows(
            "SELECT uid FROM {group_user} WHERE gid = 'admin' AND uid = ?",
            &[Arg::S(uid)],
        )
        .await?
        .is_empty();
    Ok(NcAccount {
        uid: uid.to_owned(),
        display_name: local
            .first()
            .and_then(|r| r.opt("displayname"))
            .or(sso_name),
        email: src.preference(uid, "settings", "email").await?,
        enabled: src.preference(uid, "core", "enabled").await?.as_deref() != Some("false"),
        admin,
        quota: parse_quota(&quota).ok_or_else(|| format!("cannot read the quota '{quota}'"))?,
        password,
        sso,
    })
}

/// Why this account cannot come over, if it cannot.
pub fn refusal(acc: &NcAccount) -> Option<String> {
    match User::validate_username(&acc.uid) {
        // The uid must be the username up to case (`nc_uid`), or no client
        // could sign in with it.
        Ok(name) if name.eq_ignore_ascii_case(&acc.uid) => None,
        Ok(_) => Some("the uid has surrounding spaces".into()),
        Err(e) => Some(format!("Enoiko cannot hold this uid: {e}")),
    }
}

/// Import one account completely. `Ok` also when parts failed: they are in
/// the report, and the account then stays switched off.
pub async fn import(
    src: &Source,
    dst: &Target,
    uid: &str,
    replace: bool,
) -> Result<Report, String> {
    let acc = load(src, uid).await?;
    if let Some(why) = refusal(&acc) {
        return Err(why);
    }
    clear_way(dst, &acc, replace).await?;

    let mut rep = Report::default();
    let user = create_user(dst, &acc, &mut rep).await?;
    let id = user.id();

    let drive = dst
        .drives
        .create_personal_drive_atomic(id, None)
        .await
        .map_err(|e| format!("creating the drive: {e}"))?;
    let passwords = app_passwords(src, dst, &acc, id, &mut rep).await?;
    phones::import(src, dst, &acc.uid, id, &passwords, &mut rep).await?;
    settings::import(src, dst, &acc.uid, id, &mut rep).await?;
    profile::import(src, dst, &acc.uid, id, &mut rep).await?;
    two_factor::import(src, dst, &acc.uid, id, &mut rep).await?;
    files::import(src, dst, &acc.uid, id, &drive.drive, &mut rep).await?;
    pim::import(src, dst, &acc.uid, id, &mut rep).await?;
    pim::invitations(src, dst, &acc.uid, id, acc.email.as_deref()).await?;
    if src.has_table("recent_contact").await? {
        pim::recent(src, dst, &acc.uid, id, &mut rep).await?;
    }
    if src.has_table("share_external").await? {
        received(src, dst, &acc.uid, id, &mut rep).await?;
    }
    online_status(src, dst, &acc.uid, id).await?;
    dashboard(src, dst, &acc.uid, id).await?;
    let rules = flow::import(src, dst, flow::Owner::Account(&acc.uid, id), None).await?;
    rep.tag_rules = rules.rules;
    rep.notes.extend(rules.notes);
    comments::import(src, dst, &acc.uid, id, &mut rep).await?;
    activities(src, dst, &acc.uid, id, &mut rep).await?;
    left_behind(src, &acc, &mut rep).await?;

    dst.usage
        .update_user_storage_usage(id)
        .await
        .map_err(|e| format!("storage usage: {e}"))?;
    finish(dst, &acc, id, &rep).await?;
    Ok(rep)
}

/// Make room: remove what an interrupted run (or, with `--replace`, a
/// finished one) left. Never touches an account the importer did not make.
async fn clear_way(dst: &Target, acc: &NcAccount, replace: bool) -> Result<(), String> {
    let pool = dst.pool.as_ref();
    let db = |e: sqlx::Error| format!("Enoiko database: {e}");
    let username = acc.uid.to_ascii_lowercase();
    let existing: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM auth.users WHERE username = $1")
            .bind(&username)
            .fetch_optional(pool)
            .await
            .map_err(db)?;
    let Some(existing) = existing else {
        return Ok(());
    };
    let earlier: Option<(Uuid, String)> =
        sqlx::query_as("SELECT user_id, state FROM inplace.nc_imports WHERE nc_uid = $1")
            .bind(&acc.uid)
            .fetch_optional(pool)
            .await
            .map_err(db)?;
    match earlier {
        Some((id, state)) if id == existing => {
            if state == "done" && !replace {
                return Err(
                    "already imported; --replace deletes the Enoiko account with everything \
                     changed in it since, and imports it again"
                        .into(),
                );
            }
        }
        _ => {
            return Err(format!(
                "Enoiko already has an account '{username}' that was not imported; \
                 rename or delete it first"
            ));
        }
    }
    println!(
        "  removing the earlier import (a running server answers this account's clients with \
         errors for up to {} minutes; restart it to avoid that)",
        crate::application::services::app_password_service::BASIC_AUTH_CACHE_TTL_SECS / 60
    );
    // The server may be working on the same folders.
    retry_on_deadlock("nextcloud_import.remove", || remove(pool, existing))
        .await
        .map_err(db)?;
    tracing::info!(target: "audit", event = "nextcloud_import.account_removed", user_id = %existing,
        nc_uid = %acc.uid, "👮🏻‍♂️ imported account removed to be imported again");
    Ok(())
}

async fn remove(pool: &PgPool, user: Uuid) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    // What other accounts brought along about its files: the shares step
    // brings it again, for the files as they are then. Only imported entries
    // name their actor.
    sqlx::query(
        "DELETE FROM inplace.nc_activity a USING storage.drives d
          WHERE d.default_for_user = $1 AND a.affected_user <> $1 AND a.actor_name IS NOT NULL
            AND (EXISTS (SELECT 1 FROM storage.files f WHERE f.id = a.object_id AND f.drive_id = d.id)
              OR EXISTS (SELECT 1 FROM storage.folders f WHERE f.id = a.object_id AND f.drive_id = d.id))",
    )
    .bind(user)
    .execute(&mut *tx)
    .await?;
    // Not tied to the account by a foreign key; the ids are needed again.
    sqlx::query(
        "DELETE FROM storage.nextcloud_object_ids o USING storage.drives d
          WHERE d.default_for_user = $1
            AND (EXISTS (SELECT 1 FROM storage.files f WHERE f.id = o.object_id AND f.drive_id = d.id)
              OR EXISTS (SELECT 1 FROM storage.folders f WHERE f.id = o.object_id AND f.drive_id = d.id))",
    )
    .bind(user)
    .execute(&mut *tx)
    .await?;
    crate::inplace::account_removal::delete(&mut tx, user).await?;
    tx.commit().await
}

async fn create_user(dst: &Target, acc: &NcAccount, rep: &mut Report) -> Result<User, String> {
    let pool = dst.pool.as_ref();
    let db = |e: sqlx::Error| format!("Enoiko database: {e}");
    let username = acc.uid.to_ascii_lowercase();
    let placeholder = format!("{username}@no-email.invalid");
    let email = match &acc.email {
        None => {
            rep.note("no e-mail address in Nextcloud; Enoiko needs one and got a placeholder");
            placeholder
        }
        Some(e) => {
            let e = e.trim().to_lowercase();
            let taken: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM auth.users WHERE LOWER(email) = $1)",
            )
            .bind(&e)
            .fetch_one(pool)
            .await
            .map_err(db)?;
            if taken {
                rep.note("the e-mail address belongs to another Enoiko account; got a placeholder");
                placeholder
            } else {
                e
            }
        }
    };
    let hash = match &acc.password {
        Password::Argon2(h) => Some(h.clone()),
        Password::None => None,
        Password::Unsupported => {
            rep.note(
                "the password hash is too old to take over (the account has not signed in for \
                 years); set a new password",
            );
            None
        }
    };
    let identity = acc.sso.as_ref().and_then(|s| s.identity.clone());
    let role = if acc.admin {
        UserRole::Admin
    } else {
        UserRole::User
    };
    let (issuer, subject) = identity.clone().unzip();
    let mut user = User::new(
        email,
        Some(username),
        hash,
        identity.is_some().then_some(FederationKind::Oidc),
        issuer,
        subject,
        role,
        acc.quota,
        false,
    )
    .map_err(|e| format!("creating the account: {e}"))?;
    // Switched on by `finish`: nobody signs in to half an account.
    user.deactivate();

    // Without a recorded identity the account waits for its first SSO
    // sign-in and is matched by e-mail address, like one an administrator
    // provisioned in advance.
    let pending = acc.sso.is_some() && identity.is_none();
    if pending && acc.admin {
        rep.note(
            "if Enoiko uses another sign-in provider than Nextcloud did, single sign-on has to be \
             linked by hand: Enoiko never matches administrators by e-mail",
        );
    }
    if dst.config.auth.require_verified_email {
        rep.note(
            "this server requires verified e-mail addresses and Nextcloud does not vouch for \
             this one; the account must confirm it before it can sign in",
        );
    }

    let user = if pending && !acc.admin {
        dst.users.create_sso_pending_user(user).await
    } else {
        crate::domain::repositories::user_repository::UserRepository::create_user(
            dst.users.as_ref(),
            user,
        )
        .await
    }
    .map_err(|e| format!("creating the account: {e}"))?;

    let mut tx = pool.begin().await.map_err(db)?;
    sqlx::query(
        "INSERT INTO inplace.nc_imports (nc_uid, user_id, state) VALUES ($1, $2, 'running')
         ON CONFLICT (nc_uid) DO UPDATE SET user_id = EXCLUDED.user_id, state = 'running',
             started_at = now(), finished_at = NULL, report = NULL",
    )
    .bind(&acc.uid)
    .bind(user.id())
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    sqlx::query("INSERT INTO inplace.nc_uids (user_id, nc_uid) VALUES ($1, $2)")
        .bind(user.id())
        .bind(&acc.uid)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    if let Some(name) = &acc.display_name {
        sqlx::query("INSERT INTO inplace.nc_profiles (user_id, display_name) VALUES ($1, $2)")
            .bind(user.id())
            .bind(name)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
    }
    tx.commit().await.map_err(db)?;
    Ok(user)
}

/// Clients stay signed in: see `crate::inplace::nc_tokens`. Answers which app
/// password each of Nextcloud's tokens became.
async fn app_passwords(
    src: &Source,
    dst: &Target,
    acc: &NcAccount,
    user_id: Uuid,
    rep: &mut Report,
) -> Result<HashMap<i64, Uuid>, String> {
    let rows = src
        .rows(
            "SELECT int(id) AS id, login_name, name, token, int(type) AS type, int(expires) AS expires, \
                    bool(password_invalid) AS invalid, scope \
             FROM {authtoken} WHERE uid = ? AND type <> 0 AND version = 2",
            &[Arg::S(&acc.uid)],
        )
        .await?;
    let grants = oauth::grants(src, &acc.uid).await?;
    let mut became = HashMap::new();
    let now = Utc::now();
    for r in rows {
        let grant = grants.get(&r.int("id"));
        if grant.is_some_and(oauth::Grant::abandoned) {
            continue;
        }
        let label = r.opt("name").unwrap_or_else(|| "Nextcloud".into());
        let label: String = label.chars().take(255).collect();
        // type 1 is an app password; 2 is one marked for remote wipe.
        if r.int("type") != 1 {
            rep.note(format!(
                "app password '{label}' was marked for remote wipe; not taken over"
            ));
            continue;
        }
        let expires = r
            .opt_int("expires")
            .and_then(|t| DateTime::from_timestamp(t, 0));
        let expired = expires.is_some_and(|e| e <= now);
        // Nextcloud rejects both, so taking them over would grant access. An
        // OAuth2 client's token expires every hour, though, and its refresh
        // token does not.
        if r.int("invalid") != 0 || (expired && grant.is_none()) {
            rep.note(format!(
                "app password '{label}' is no longer valid in Nextcloud; not taken over"
            ));
            continue;
        }
        let scopes = nextcloud_app_password_scopes();
        let scopes = token_scopes(scopes, r.opt("scope").as_deref());
        let (hash, prefix) = crate::inplace::nc_tokens::row_for_digest(&if expired {
            // Holds the grant's place until the client refreshes; no token
            // has this digest, so nobody signs in with it.
            "expired".into()
        } else {
            r.text("token")
        });
        let stored = dst
            .app_passwords
            .create(AppPassword::new(
                user_id,
                label,
                hash,
                prefix,
                scopes.to_wire(),
                // Of a grant only the access token runs out (below). A deadline
                // here would have the cleanup job delete the grant with it.
                expires.filter(|_| grant.is_none()),
                AppPasswordOrigin::Nextcloud,
            ))
            .await
            .map_err(|e| format!("app password: {e}"))?;
        became.insert(r.int("id"), stored.id);
        if let Some(grant) = grant {
            grant
                .store(dst, user_id, stored.id, expires.unwrap_or(now))
                .await?;
            rep.oauth_grants += 1;
        } else {
            rep.app_passwords += 1;
        }

        let login = r.text("login_name").to_lowercase();
        if !login.is_empty() && login != acc.uid.to_lowercase() {
            sqlx::query(
                "INSERT INTO inplace.nc_login_names (login_name, user_id) VALUES ($1, $2)
                 ON CONFLICT (login_name) DO NOTHING",
            )
            .bind(&login)
            .bind(user_id)
            .execute(dst.pool.as_ref())
            .await
            .map_err(|e| format!("Enoiko database: {e}"))?;
        }
    }
    Ok(became)
}

/// Nextcloud's one per-token restriction: `{"filesystem":false}` ("no
/// access to files"). Such a token creates and sees no shares there either: a
/// link would be a way around the restriction. An unreadable scope restricts,
/// too.
fn token_scopes(default: ScopeSet, scope: Option<&str>) -> ScopeSet {
    let Some(raw) = scope else {
        return default;
    };
    let files = match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(serde_json::Value::Null) => true,
        Ok(v) => match v.get("filesystem") {
            None => true,
            Some(f) => f.as_bool().unwrap_or(false),
        },
        Err(_) => false,
    };
    if files {
        default
    } else {
        default
            .iter()
            .filter(|(s, _)| !matches!(s, Scope::Files | Scope::Sharing))
            .fold(ScopeSet::empty(), |set, (s, a)| set.with(s, a))
    }
}

/// Which widgets the dashboard shows, in which order. Nextcloud keeps each list
/// as `a,b,c`.
async fn dashboard(src: &Source, dst: &Target, uid: &str, user: Uuid) -> Result<(), String> {
    let list = async |key: &str| -> Result<Option<Vec<String>>, String> {
        let stored = src.preference(uid, "dashboard", key).await?;
        Ok(stored.map(|v| {
            crate::inplace::dashboard::sanitized(v.split(',').map(str::to_owned).collect())
        }))
    };
    let (layout, statuses) = (list("layout").await?, list("statuses").await?);
    if layout.is_none() && statuses.is_none() {
        return Ok(());
    }
    sqlx::query("INSERT INTO inplace.nc_dashboard (user_id, layout, statuses) VALUES ($1, $2, $3)")
        .bind(user)
        .bind(layout)
        .bind(statuses)
        .execute(dst.pool.as_ref())
        .await
        .map(|_| ())
        .map_err(|e| format!("dashboard: {e}"))
}

/// What other servers shared with the account. It needs nobody else here.
async fn received(
    src: &Source,
    dst: &Target,
    uid: &str,
    user: Uuid,
    rep: &mut Report,
) -> Result<(), String> {
    let rows = src
        .rows(
            "SELECT int(share_type) AS share_type, remote, remote_id, refresh_token AS secret, \
                    name, owner, mountpoint, int(accepted) AS accepted \
             FROM {share_external} WHERE \"user\" = ? ORDER BY id",
            &[Arg::S(uid)],
        )
        .await?;
    for r in rows {
        let Some(secret) = r.opt("secret").filter(|_| r.int("share_type") == 0) else {
            rep.notes.push(format!(
                "'{}', shared from another server, is not imported",
                r.text("name")
            ));
            continue;
        };
        let mountpoint = r.opt("mountpoint").filter(|_| r.int("accepted") == 1);
        let favorites = match &mountpoint {
            Some(place) => favorites::remote(src, uid, place).await?,
            None => Vec::new(),
        };
        rep.favorites += favorites.len() as u64;
        let known = Known {
            remote: r.text("remote"),
            remote_id: r.text("remote_id"),
            secret,
            name: r.text("name"),
            owner_name: r.text("owner"),
            mountpoint,
            favorites,
        };
        incoming::adopt(&dst.pool, user, &known)
            .await
            .map_err(|e| format!("Enoiko database: {e}"))?;
        rep.received += 1;
    }
    Ok(())
}

/// The online status and its message (decision `nc-user-status.md`). Not the
/// one Nextcloud sets aside, under another name, during a call.
async fn online_status(src: &Source, dst: &Target, uid: &str, user: Uuid) -> Result<(), String> {
    if !src.has_table("user_status").await? {
        return Ok(());
    }
    let rows = src
        .rows(
            "SELECT status, int(status_timestamp) AS at, bool(is_user_defined) AS chosen, message_id, \
                    custom_icon, custom_message, int(clear_at) AS clear_at \
             FROM {user_status} WHERE user_id = ?",
            &[Arg::S(uid)],
        )
        .await?;
    if let Some(r) = rows.first() {
        sqlx::query(
            "INSERT INTO inplace.nc_user_status
                    (user_id, status, status_at, is_user_defined, message, message_id, icon, clear_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(user)
        .bind(r.text("status"))
        .bind(r.int("at"))
        .bind(r.int("chosen") != 0)
        .bind(r.opt("custom_message"))
        .bind(r.opt("message_id"))
        .bind(r.opt("custom_icon"))
        .bind(r.opt_int("clear_at"))
        .execute(dst.pool.as_ref())
        .await
        .map_err(|e| format!("Enoiko database: {e}"))?;
    }
    Ok(())
}

async fn activities(
    src: &Source,
    dst: &Target,
    uid: &str,
    user: Uuid,
    rep: &mut Report,
) -> Result<(), String> {
    let mut here = here(dst).await?;
    here.insert(uid.to_owned(), user);
    let out = activity::carry(src, dst, uid, &here, uids(src).await?).await?;
    rep.activities = out.added;
    rep.left_behind(
        out.waiting.values().sum::<u64>() as i64,
        "activities on files of other accounts: they come over with the shares",
    );
    rep.left_behind(
        out.left,
        "activities on calendars, contacts, tags, security and the like: Enoiko only has \
         those on files, shares and comments",
    );
    Ok(())
}

/// Everything of the account that has no home in Enoiko yet.
async fn left_behind(src: &Source, acc: &NcAccount, rep: &mut Report) -> Result<(), String> {
    let shares = src
        .rows(
            "SELECT COUNT(*) AS n FROM {share} WHERE uid_owner = ? OR uid_initiator = ?",
            &[Arg::S(&acc.uid), Arg::S(&acc.uid)],
        )
        .await?
        .first()
        .map_or(0, |r| r.int("n"));
    rep.left_behind(shares, "shares: they come over in the separate last step");
    Ok(())
}

/// Record the result and, if nothing failed, switch the account on.
async fn finish(dst: &Target, acc: &NcAccount, id: Uuid, rep: &Report) -> Result<(), String> {
    let db = |e: sqlx::Error| format!("Enoiko database: {e}");
    let clean = rep.problems.is_empty();
    let mut tx = dst.pool.begin().await.map_err(db)?;
    sqlx::query(
        "UPDATE inplace.nc_imports SET state = $2, finished_at = now(), report = $3 WHERE nc_uid = $1",
    )
    .bind(&acc.uid)
    .bind(if clean { "done" } else { "running" })
    .bind(Json(rep))
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    if clean && acc.enabled {
        sqlx::query("UPDATE auth.users SET active = TRUE, updated_at = now() WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
    }
    dst.settle(tx).await.map_err(db)?;
    tracing::info!(target: "audit", event = "nextcloud_import.account_imported", user_id = %id,
        nc_uid = %acc.uid, active = clean && acc.enabled, problems = rep.problems.len(),
        "👮🏻‍♂️ account imported from Nextcloud");
    Ok(())
}

/// Nextcloud's `5 GB`, `1.5 TB`, `none`, or plain bytes → bytes, 0 =
/// unlimited (Enoiko's convention). A quota of zero bytes becomes one byte:
/// it must not turn into "unlimited".
pub(crate) fn parse_quota(q: &str) -> Option<i64> {
    let q = q.trim().to_ascii_lowercase();
    if q == "none" || q == "default" || q.is_empty() {
        return Some(0);
    }
    let split = q
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(q.len());
    let number: f64 = q[..split].parse().ok()?;
    let power = match q[split..].trim() {
        "" | "b" => 0,
        "k" | "kb" => 1,
        "m" | "mb" => 2,
        "g" | "gb" => 3,
        "t" | "tb" => 4,
        "p" | "pb" => 5,
        _ => return None,
    };
    let bytes = number * 1024f64.powi(power);
    (bytes.is_finite() && bytes < i64::MAX as f64).then_some((bytes as i64).max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotas() {
        assert_eq!(parse_quota("5 GB"), Some(5 << 30));
        assert_eq!(parse_quota("1.5 TB"), Some(3 << 39));
        assert_eq!(parse_quota("1048576"), Some(1 << 20));
        assert_eq!(parse_quota("none"), Some(0));
        // "0 B" forbids uploads in Nextcloud; 0 would mean unlimited here.
        assert_eq!(parse_quota("0 B"), Some(1));
        assert_eq!(parse_quota("many"), None);
    }

    #[test]
    fn a_token_without_file_access_does_not_gain_it() {
        let all = nextcloud_app_password_scopes();
        let wire = |s: Option<&str>| token_scopes(all, s).to_wire();
        assert_eq!(wire(None), all.to_wire());
        assert_eq!(wire(Some("null")), all.to_wire());
        assert_eq!(wire(Some("{\"filesystem\":true}")), all.to_wire());
        for restricted in [
            "{\"filesystem\":false}",
            "{\"filesystem\":\"x\"}",
            "garbage",
        ] {
            let got = wire(Some(restricted));
            // Sharing would reach the files again, through a link.
            assert!(
                !got.contains(":files") && !got.contains(":sharing"),
                "{restricted}: {got}"
            );
            assert!(got.contains(":calendar"), "{restricted}: {got}");
        }
    }
}
