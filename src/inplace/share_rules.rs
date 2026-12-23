//! Who may share, and whom the share sheet offers: Nextcloud's sharing
//! settings, read from the app config (decision `nc-app-config.md`).
//!
//! * `shareapi_exclude_groups` (`no`, `yes` = the listed groups may not
//!   share, `allow` = only they may) with `shareapi_exclude_groups_list`
//!   (JSON array or comma list of group names): [`sharing_disabled`];
//! * the share sheet's enumeration ([`Enumeration`]):
//!   `shareapi_allow_share_dialog_user_enumeration`,
//!   `shareapi_restrict_user_enumeration_to_group`, `…_to_phone`, the
//!   `shareapi_restrict_user_enumeration_full_match*` switches,
//!   `shareapi_only_share_with_group_members` (+ `…_exclude_group_list`)
//!   and `shareapi_allow_group_sharing`.
//!
//! Group names here are Nextcloud's group ids. Upstream's built-in group
//! of all internal accounts is no group to Nextcloud and never counts as a
//! shared one.

use std::collections::{HashMap, HashSet};

use sqlx::PgPool;
use uuid::Uuid;

use super::app_config;
use crate::common::di::AppState;
use crate::domain::entities::subject_group::INTERNAL_GROUP_ID;

/// The groups of each of `users`, by name.
pub async fn groups_of(
    pool: &PgPool,
    users: &[Uuid],
) -> Result<HashMap<Uuid, HashSet<String>>, sqlx::Error> {
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT m.member_user_id, g.name::text FROM auth.subject_group_members m
           JOIN auth.subject_groups g ON g.id = m.group_id
          WHERE m.member_user_id = ANY($1) AND g.id <> $2",
    )
    .bind(users)
    .bind(INTERNAL_GROUP_ID)
    .fetch_all(pool)
    .await?;
    let mut out: HashMap<Uuid, HashSet<String>> = HashMap::new();
    for (user, group) in rows {
        out.entry(user).or_default().insert(group);
    }
    Ok(out)
}

/// The settings that are lists of groups.
pub(in crate::inplace) const GROUP_LISTS: [&str; 2] = [
    "shareapi_exclude_groups_list",
    "shareapi_only_share_with_group_members_exclude_group_list",
];

/// A list of group names as Nextcloud stores one: a JSON array, or a
/// comma list as older versions (and scripts) wrote it.
pub(in crate::inplace) fn group_list(raw: &str) -> HashSet<String> {
    if let Ok(list) = serde_json::from_str::<Vec<String>>(raw) {
        return list.into_iter().collect();
    }
    raw.split(',')
        .map(str::trim)
        .filter(|g| !g.is_empty())
        .map(str::to_owned)
        .collect()
}

async fn text(state: &AppState, key: &str) -> Option<String> {
    app_config::value(state.db_pool.as_deref()?, "core", key).await
}

/// Nextcloud's `sharingDisabledForUser`: the user is in a group that may
/// not share, or (`allow`) in none of the groups that may.
pub async fn sharing_disabled(state: &AppState, user: Uuid) -> bool {
    let mode = text(state, "shareapi_exclude_groups")
        .await
        .unwrap_or_default();
    if mode.is_empty() || mode == "no" {
        return false;
    }
    let listed = group_list(
        &text(state, "shareapi_exclude_groups_list")
            .await
            .unwrap_or_default(),
    );
    let Some(pool) = state.db_pool.as_deref() else {
        return false;
    };
    let mine = match groups_of(pool, &[user]).await {
        Ok(mut g) => g.remove(&user).unwrap_or_default(),
        Err(e) => {
            // Refuse rather than let an excluded user share.
            tracing::warn!(target: "oxicloud::inplace", error = %e, "group lookup failed");
            return true;
        }
    };
    let in_list = mine.iter().any(|g| listed.contains(g));
    if mode == "allow" { !in_list } else { in_list }
}

/// Whom a new share goes to, for [`may_share`].
pub enum To<'a> {
    /// A link, an address, another server.
    Anyone,
    User(Uuid),
    /// A group, by its Nextcloud name.
    Group(&'a str),
}

/// Whether the caller may make a share, under Nextcloud's settings; the
/// refusal is Nextcloud's message (403). Each refusal is an audit line.
pub async fn may_share(state: &AppState, caller: Uuid, to: To<'_>) -> Result<(), &'static str> {
    let refuse = |reason: &'static str, message: &'static str| {
        tracing::info!(
            target: "audit",
            event = "nc_share.rejected",
            reason,
            caller_id = %caller,
            "👮🏻‍♂️ share refused by the administrator's sharing settings: {message}",
        );
        Err(message)
    };
    if sharing_disabled(state, caller).await {
        return refuse(
            "sharing_disabled_for_user",
            "Sharing is not allowed for you.",
        );
    }
    let rules = match to {
        To::Anyone => return Ok(()),
        _ => Enumeration::load(state).await,
    };
    if matches!(to, To::Group(_)) && !rules.group_sharing {
        return refuse("group_sharing_off", "Group sharing is not allowed.");
    }
    if !rules.group_only {
        return Ok(());
    }
    let Some(pool) = state.db_pool.as_deref() else {
        return refuse("no_database", "Sharing is not allowed for you.");
    };
    let ids = match to {
        To::User(u) => vec![caller, u],
        _ => vec![caller],
    };
    let Ok(groups) = groups_of(pool, &ids).await else {
        return refuse("group_lookup_failed", "Sharing is not allowed for you.");
    };
    let none = HashSet::new();
    let mine: HashSet<&String> = groups
        .get(&caller)
        .unwrap_or(&none)
        .iter()
        .filter(|g| !rules.group_only_except.contains(*g))
        .collect();
    match to {
        To::User(u) => {
            let theirs = groups.get(&u).unwrap_or(&none);
            if !theirs.iter().any(|g| mine.contains(g)) {
                return refuse(
                    "not_a_group_member",
                    "Sharing is only allowed with group members.",
                );
            }
        }
        To::Group(g) => {
            if !mine.iter().any(|m| m.eq_ignore_ascii_case(g)) {
                return refuse(
                    "not_an_own_group",
                    "Sharing is only allowed within your own groups.",
                );
            }
        }
        To::Anyone => {}
    }
    Ok(())
}

/// How the share sheet may list people and groups.
#[derive(Debug, Clone)]
pub struct Enumeration {
    /// List people who only partly match.
    pub enumerate: bool,
    /// … only those who share a group with the caller.
    pub to_group: bool,
    /// … only those in the caller's phone book (none are kept here).
    pub to_phone: bool,
    pub full_match: bool,
    pub full_match_uid: bool,
    pub full_match_display: bool,
    pub full_match_email: bool,
    pub ignore_second_display: bool,
    /// Offer only people who share a group with the caller, and only the
    /// caller's groups.
    pub group_only: bool,
    /// Groups that do not count for `group_only`.
    pub group_only_except: HashSet<String>,
    pub group_sharing: bool,
}

impl Enumeration {
    pub async fn load(state: &AppState) -> Self {
        let on =
            async |key: &str, default: bool| app_config::flag(state, "core", key, default).await;
        let enumerate = on("shareapi_allow_share_dialog_user_enumeration", true).await;
        let group_only = on("shareapi_only_share_with_group_members", false).await;
        let group_only_except = if group_only {
            group_list(
                &text(
                    state,
                    "shareapi_only_share_with_group_members_exclude_group_list",
                )
                .await
                .unwrap_or_default(),
            )
        } else {
            HashSet::new()
        };
        Self {
            enumerate,
            to_group: on("shareapi_restrict_user_enumeration_to_group", false).await,
            to_phone: on("shareapi_restrict_user_enumeration_to_phone", false).await,
            full_match: on("shareapi_restrict_user_enumeration_full_match", true).await,
            full_match_uid: on(
                "shareapi_restrict_user_enumeration_full_match_user_id",
                true,
            )
            .await,
            full_match_display: on(
                "shareapi_restrict_user_enumeration_full_match_displayname",
                true,
            )
            .await,
            full_match_email: on("shareapi_restrict_user_enumeration_full_match_email", true).await,
            ignore_second_display: on(
                "shareapi_restrict_user_enumeration_full_match_ignore_second_dn",
                false,
            )
            .await,
            group_only,
            group_only_except,
            group_sharing: app_config::value_or(
                state,
                "core",
                "shareapi_allow_group_sharing",
                "yes",
            )
            .await
                != "no",
        }
    }

    /// Whether a display name is an exact match, Nextcloud's way: equal
    /// ignoring case, or with ` (…)` at its end left off when so set.
    pub fn display_matches(&self, display: &str, search: &str) -> bool {
        let (display, search) = (display.to_lowercase(), search.to_lowercase());
        if display == search {
            return true;
        }
        self.ignore_second_display
            && display
                .rfind(" (")
                .filter(|_| display.ends_with(')'))
                .is_some_and(|at| display[..at].trim() == search)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_lists_in_both_forms() {
        let want: HashSet<String> = ["a".into(), "b c".into()].into();
        assert_eq!(group_list(r#"["a","b c"]"#), want);
        assert_eq!(group_list("a, b c"), want);
        assert!(group_list("").is_empty());
    }
}
