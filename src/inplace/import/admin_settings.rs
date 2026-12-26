//! What an administrator set for sharing (decision
//! `inplace/docs/decisions/nc-app-config.md`): exactly the settings Enoiko
//! acts on, [`ACTED_ON`]. Taken over with the first account, so that nobody
//! shares under looser rules while the accounts move.

use std::collections::BTreeSet;

use sqlx::PgPool;

use super::source::Source;
use super::target::Target;
use crate::inplace::app_config::ACTED_ON;
use crate::inplace::share_rules::{GROUP_LISTS, group_list};

/// Take them over, once: what an administrator changed in Enoiko since, a
/// reset to the default included, stays. Returns how many there were, or
/// `None` if that is done.
pub async fn import(src: &Source, dst: &Target) -> Result<Option<usize>, String> {
    let mut settings = Vec::new();
    for (app, key) in ACTED_ON {
        if let Some(value) = src.app_config(app, key).await? {
            settings.push((*app, *key, value));
        }
    }
    let mut tx = dst.pool.begin().await.map_err(db)?;
    let first = sqlx::query(
        "UPDATE inplace.nc_instance SET settings_taken = TRUE WHERE NOT settings_taken",
    )
    .execute(&mut *tx)
    .await
    .map_err(db)?
    .rows_affected()
        > 0;
    if !first {
        return Ok(None);
    }
    for (app, key, value) in &settings {
        sqlx::query(
            "INSERT INTO inplace.nc_appconfig (appid, configkey, configvalue)
             VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
        )
        .bind(app)
        .bind(key)
        .bind(value)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    }
    tx.commit().await.map_err(db)?;
    Ok(Some(settings.len()))
}

/// The groups the settings name.
pub async fn listed_groups(pool: &PgPool) -> Result<BTreeSet<String>, String> {
    let lists: Vec<String> = sqlx::query_scalar(
        "SELECT configvalue FROM inplace.nc_appconfig
          WHERE appid = 'core' AND configkey = ANY($1)",
    )
    .bind(&GROUP_LISTS[..])
    .fetch_all(pool)
    .await
    .map_err(db)?;
    Ok(lists.iter().flat_map(|l| group_list(l)).collect())
}

/// Group `gid` is called `name` in Enoiko: so do the settings, or a group
/// that may not share would be allowed to.
pub async fn rename_group(pool: &PgPool, gid: &str, name: &str) -> Result<(), String> {
    for key in GROUP_LISTS {
        let list: Option<String> = sqlx::query_scalar(
            "SELECT configvalue FROM inplace.nc_appconfig WHERE appid = 'core' AND configkey = $1",
        )
        .bind(key)
        .fetch_optional(pool)
        .await
        .map_err(db)?;
        let Some(new) = list.and_then(|l| renamed(&l, gid, name)) else {
            continue;
        };
        sqlx::query(
            "UPDATE inplace.nc_appconfig SET configvalue = $2
              WHERE appid = 'core' AND configkey = $1",
        )
        .bind(key)
        .bind(new)
        .execute(pool)
        .await
        .map_err(db)?;
    }
    Ok(())
}

/// `list` with `gid` under its new name; `None` if it is not in there.
fn renamed(list: &str, gid: &str, name: &str) -> Option<String> {
    let mut groups: BTreeSet<String> = group_list(list).into_iter().collect();
    if !groups.remove(gid) {
        return None;
    }
    groups.insert(name.to_owned());
    serde_json::to_string(&groups).ok()
}

fn db(e: sqlx::Error) -> String {
    format!("Enoiko database: {e}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_follow_a_renamed_group() {
        assert_eq!(
            renamed(r#"["family","Büro 2. OG"]"#, "Büro 2. OG", "Buero-2.-OG").as_deref(),
            Some(r#"["Buero-2.-OG","family"]"#)
        );
        assert_eq!(renamed(r#"["family"]"#, "Büro 2. OG", "x"), None);
    }
}
