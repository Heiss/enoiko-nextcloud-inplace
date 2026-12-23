//! Nextcloud's rules that tag files (`files_automatedtagging`): an account's
//! own with the account, everyone's with the first import, like the tags.
//! Decision: `inplace/docs/decisions/nc-flow.md`.
//!
//! A rule that asks for a group waits for the last step, which brings the
//! groups. Until then nobody would be in one, and "not in group X" would tag
//! everybody's files.
//!
//! What came over once is not touched again (`inplace.nc_import_flow_rules`),
//! so rules changed or deleted in Enoiko stay that way. An account's own go
//! and come back with it.

use std::collections::{BTreeMap, HashMap};

use sqlx::types::Json;
use uuid::Uuid;

use super::source::{Arg, Source};
use super::tags;
use super::target::Target;
use crate::inplace::flow::ADMIN_GROUP;
use crate::inplace::flow::rule::{CHECK_PREFIX, Check};

const TAGGING: &str = "OCA\\FilesAutomatedTagging\\Operation";

/// No tag has this number. A rule about a deleted tag keeps it in that
/// tag's place: Nextcloud's number may be another tag's here, and without
/// it a rule that does nothing would begin to set its other tags.
const NO_TAG: i64 = 0;

/// Whose rules.
#[derive(Clone, Copy)]
pub enum Owner<'a> {
    Everyone,
    Account(&'a str, Uuid),
}

#[derive(Default)]
pub struct Outcome {
    pub rules: u64,
    pub notes: Vec<String>,
}

/// `groups`: Enoiko's name of each of Nextcloud's groups, `None` before the
/// last step.
pub async fn import(
    src: &Source,
    dst: &Target,
    owner: Owner<'_>,
    groups: Option<&HashMap<String, String>>,
) -> Result<Outcome, String> {
    let mut out = Outcome::default();
    if !src.has_table("flow_operations_scope").await? {
        return Ok(out);
    }
    let (scope, uid, user) = match owner {
        Owner::Everyone => (0, "", None),
        Owner::Account(uid, id) => (1, uid, Some(id)),
    };
    let rows = src
        .rows(
            "SELECT int(o.id) AS id, o.class, o.name, text(o.checks) AS checks, \
                    text(o.operation) AS operation \
             FROM {flow_operations} o JOIN {flow_operations_scope} s ON s.operation_id = o.id \
             WHERE s.type = ? AND (s.type = 0 OR s.value = ?) ORDER BY o.id",
            &[Arg::I(scope), Arg::S(uid)],
        )
        .await?;
    if rows.is_empty() {
        return Ok(out);
    }
    // Rules of an app that is switched off do nothing in Nextcloud either.
    let on = src
        .app_config("files_automatedtagging", "enabled")
        .await?
        .is_some_and(|v| v != "no");
    let known: Vec<i64> = sqlx::query_scalar("SELECT nc_id FROM inplace.nc_import_flow_rules")
        .fetch_all(dst.pool.as_ref())
        .await
        .map_err(db)?;
    let checks = checks(src).await?;
    let tags = tags::tags(src, dst).await?;
    let mut others: BTreeMap<String, i64> = BTreeMap::new();
    for r in rows {
        let class = r.text("class");
        if class.trim_start_matches('\\') != TAGGING {
            *others.entry(class).or_default() += 1;
            continue;
        }
        let id = r.int("id");
        if !on || known.contains(&id) {
            continue;
        }
        let name = r.text("name");
        let rule = match rule(
            &r.text("checks"),
            &r.text("operation"),
            &checks,
            &tags,
            groups,
        ) {
            Ok(Some(rule)) => rule,
            Ok(None) => continue,
            Err(e) => {
                out.notes
                    .push(format!("rule {id} '{name}' for tags left out: {e}"));
                continue;
            }
        };
        if let Some(e) = rule.checks.iter().find_map(|c| c.compile().err()) {
            out.notes.push(format!(
                "rule {id} '{name}' for tags is here but does nothing: {e}"
            ));
        }
        let mut tx = dst.pool.begin().await.map_err(db)?;
        sqlx::query(
            "INSERT INTO inplace.nc_flow_rules (user_id, name, checks, tags)
             VALUES ($1, $2, $3, $4)",
        )
        .bind(user)
        .bind(name)
        .bind(Json(&rule.checks))
        .bind(&rule.tags)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        sqlx::query("INSERT INTO inplace.nc_import_flow_rules (nc_id, user_id) VALUES ($1, $2)")
            .bind(id)
            .bind(user)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        tx.commit().await.map_err(db)?;
        out.rules += 1;
    }
    for (class, n) in others {
        out.notes
            .push(format!("{n} workflow rules of {class}: no place for them"));
    }
    Ok(out)
}

/// Nextcloud's conditions; rules share them.
async fn checks(src: &Source) -> Result<HashMap<i64, Check>, String> {
    Ok(src
        .rows(
            "SELECT int(id) AS id, class, operator, text(value) AS value FROM {flow_checks}",
            &[],
        )
        .await?
        .iter()
        .map(|r| {
            let check = Check {
                class: r.text("class"),
                operator: r.text("operator"),
                value: r.text("value"),
            };
            (r.int("id"), check)
        })
        .collect())
}

#[derive(Debug, PartialEq)]
struct Rule {
    checks: Vec<Check>,
    tags: Vec<i64>,
}

/// The rule in Enoiko's numbers and names. `None`: it waits for the groups.
fn rule(
    ids: &str,
    operation: &str,
    checks: &HashMap<i64, Check>,
    tags: &HashMap<i64, Option<i64>>,
    groups: Option<&HashMap<String, String>>,
) -> Result<Option<Rule>, String> {
    let tag = |id: &str| {
        let id = id.trim().parse().ok();
        id.and_then(|id: i64| tags.get(&id).copied().flatten())
            .unwrap_or(NO_TAG)
    };
    let ids: Vec<i64> = serde_json::from_str(ids).map_err(|_| "its conditions are unreadable")?;
    let mut out = Vec::new();
    for id in ids {
        // Without one of its conditions a rule would match more.
        let mut c = checks
            .get(&id)
            .cloned()
            .ok_or("one of its conditions is missing")?;
        c.class = format!("{CHECK_PREFIX}{}", c.kind());
        match c.kind() {
            "FileSystemTags" => c.value = tag(&c.value).to_string(),
            "UserGroupMembership" if c.value != ADMIN_GROUP => match groups {
                None => return Ok(None),
                // No group can have such a name.
                Some(g) => c.value = g.get(&c.value).cloned().unwrap_or(format!("({})", c.value)),
            },
            _ => {}
        }
        out.push(c);
    }
    if out.is_empty() {
        return Err("it has no conditions".into());
    }
    Ok(Some(Rule {
        checks: out,
        tags: operation.split(',').map(tag).collect(),
    }))
}

fn db(e: sqlx::Error) -> String {
    format!("rules for tags: {e}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(kind: &str, operator: &str, value: &str) -> Check {
        Check {
            class: format!("{CHECK_PREFIX}{kind}"),
            operator: operator.into(),
            value: value.into(),
        }
    }

    #[test]
    fn a_rule_gets_enoikos_tags_and_groups() {
        let checks = HashMap::from([
            (1, check("FileSystemTags", "is", "12")),
            (2, check("UserGroupMembership", "!is", "Büro")),
            (3, check("FileSystemTags", "is", "13")),
            (4, check("UserGroupMembership", "is", "gone")),
        ]);
        // 13 was deleted in Enoiko, 14 in Nextcloud.
        let tags = HashMap::from([(12, Some(7)), (13, None)]);
        let groups = HashMap::from([("Büro".to_owned(), "Buero".to_owned())]);
        let go = |ids, op, g| rule(ids, op, &checks, &tags, g);

        assert_eq!(
            go("[1,2]", "12", Some(&groups)),
            Ok(Some(Rule {
                checks: vec![
                    check("FileSystemTags", "is", "7"),
                    check("UserGroupMembership", "!is", "Buero"),
                ],
                tags: vec![7],
            }))
        );
        // A deleted tag must neither vanish nor become some other tag.
        let dead = go("[3,4]", "12,13,14", Some(&groups)).unwrap().unwrap();
        assert_eq!(dead.tags, [7, NO_TAG, NO_TAG]);
        assert_eq!(dead.checks[0].value, "0");
        assert_eq!(dead.checks[1].value, "(gone)");
        // Before the groups are here "not in group X" would be true for all.
        assert_eq!(go("[2]", "12", None), Ok(None));
        // Fewer conditions would match more files.
        assert!(go("[1,99]", "12", None).is_err());
        assert!(go("[]", "12", None).is_err());
    }
}
