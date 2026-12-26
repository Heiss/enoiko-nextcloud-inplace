//! The profile of an account, as Nextcloud keeps it: what someone says about
//! themselves, how far it may travel (`scope`) and who sees it on the
//! profile page (`visibility`) (decision `nc-profile.md`).
//!
//! `inplace.nc_profile_fields` (schema step 206) has a row for what was
//! changed; everything else is Nextcloud's default. Display name, address
//! of the mailbox and picture are kept where they always were; only their
//! scope and visibility are here.

pub mod ocs;
pub mod web;

use std::collections::HashMap;
use std::sync::LazyLock;

use chrono::{Offset, Utc};
use chrono_tz::Tz;
use sqlx::PgPool;
use uuid::Uuid;

use crate::inplace::language::phrase;

/// A field of the profile and Nextcloud's defaults for it.
pub struct Field {
    pub name: &'static str,
    pub scope: &'static str,
    /// `None`: the profile page has no such thing.
    pub visibility: Option<Visibility>,
    /// Whether the text itself is kept here.
    pub kept: bool,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    /// To everyone who has the address of the page.
    Show,
    ShowUsersOnly,
    Hide,
}

impl Visibility {
    fn name(self) -> &'static str {
        match self {
            Self::Show => "show",
            Self::ShowUsersOnly => "show_users_only",
            Self::Hide => "hide",
        }
    }

    /// Nextcloud takes any word and shows nothing for one it doesn't know.
    fn read(word: &str) -> Self {
        match word {
            "show" => Self::Show,
            "show_users_only" => Self::ShowUsersOnly,
            _ => Self::Hide,
        }
    }
}

/// Who looks at a profile page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Viewer {
    /// The account it is about.
    Own,
    /// Someone who is signed in.
    User,
    /// Anyone else.
    Visitor,
}

impl Viewer {
    pub fn of(caller: Uuid, target: Uuid) -> Self {
        if caller == target {
            Self::Own
        } else {
            Self::User
        }
    }
}

/// A switch of the operator's that is on unless it is turned off.
fn unless_off(name: &str) -> bool {
    !std::env::var(name).is_ok_and(|v| v == "false" || v == "0")
}

/// Nextcloud's `profile.enabled`: whether this server has profile pages.
pub fn on_here() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| unless_off("ENOIKO_NEXTCLOUD_PROFILES"));
    *ON
}

/// Nextcloud's `profile_enabled_by_default`: whether an account that has not
/// chosen has a page.
fn on_by_default() -> bool {
    static ON: LazyLock<bool> =
        LazyLock::new(|| unless_off("ENOIKO_NEXTCLOUD_PROFILES_BY_DEFAULT"));
    *ON
}

const LOCAL: &str = "v2-local";
const FEDERATED: &str = "v2-federated";
const PRIVATE: &str = "v2-private";

const fn field(
    name: &'static str,
    scope: &'static str,
    visibility: Option<Visibility>,
    kept: bool,
) -> Field {
    Field {
        name,
        scope,
        visibility,
        kept,
    }
}

const SHOW: Option<Visibility> = Some(Visibility::Show);
const USERS: Option<Visibility> = Some(Visibility::ShowUsersOnly);

/// Every field, in the order of Nextcloud's settings page.
pub const FIELDS: [Field; 17] = [
    field("avatar", FEDERATED, SHOW, false),
    field("displayname", FEDERATED, SHOW, false),
    field("email", FEDERATED, USERS, false),
    field("phone", LOCAL, USERS, true),
    field("address", LOCAL, USERS, true),
    field("birthdate", LOCAL, None, true),
    field("website", LOCAL, SHOW, true),
    field("twitter", LOCAL, SHOW, true),
    field("bluesky", LOCAL, SHOW, true),
    field("fediverse", LOCAL, SHOW, true),
    field("organisation", LOCAL, SHOW, true),
    field("role", LOCAL, SHOW, true),
    field("headline", LOCAL, SHOW, true),
    field("biography", LOCAL, SHOW, true),
    field("pronouns", FEDERATED, SHOW, true),
    field("profile_enabled", LOCAL, None, true),
    // No property of the account in Nextcloud, but kept like one here.
    field("timezone", LOCAL, None, true),
];

pub fn field_of(name: &str) -> Option<&'static Field> {
    FIELDS.iter().find(|f| f.name == name)
}

/// Letters of a text field, Nextcloud's limit.
const LONGEST: usize = 2048;

/// `value` as it is kept, or `None` where Nextcloud refuses it.
pub fn cleaned(name: &str, value: &str) -> Option<String> {
    if value.chars().count() > LONGEST {
        return None;
    }
    if value.is_empty() {
        return Some(String::new());
    }
    match name {
        "phone" => phone(value),
        "website" => {
            let host = value
                .strip_prefix("https://")
                .or_else(|| value.strip_prefix("http://"))?;
            let url = url::Url::parse(value).ok()?;
            (!host.starts_with('/') && url.has_host() && !value.contains(char::is_whitespace))
                .then(|| value.to_owned())
        }
        "twitter" => {
            let name = value.strip_prefix('@').unwrap_or(value);
            let fits = (2..=15).contains(&name.len());
            (fits && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
                .then(|| name.to_owned())
        }
        "bluesky" => is_host(value).then(|| value.to_owned()),
        "fediverse" => {
            // Nextcloud also asks the other server whether it knows the
            // name; here nothing is sent anywhere for a profile.
            let (name, host) = value.strip_prefix('@').unwrap_or(value).split_once('@')?;
            let named = !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b));
            (named && host.contains('.') && is_host(host)).then(|| format!("{name}@{host}"))
        }
        "timezone" => value.parse::<Tz>().ok().map(|_| value.to_owned()),
        _ => Some(value.to_owned()),
    }
}

/// `+49 151 1234567` → `+491511234567`. A number without the country is
/// refused, as on a Nextcloud that was not told its own.
fn phone(value: &str) -> Option<String> {
    let digits: String = value
        .strip_prefix('+')?
        .chars()
        .filter(|c| !matches!(c, ' ' | '-' | '.' | '/' | '(' | ')'))
        .collect();
    ((7..=15).contains(&digits.len())
        && !digits.starts_with('0')
        && digits.bytes().all(|b| b.is_ascii_digit()))
    .then(|| format!("+{digits}"))
}

fn is_host(s: &str) -> bool {
    s.len() <= 253
        && s.split('.').all(|part| {
            !part.is_empty()
                && !part.starts_with('-')
                && !part.ends_with('-')
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

/// `scope` in today's words, if it is one and this field may have it: name
/// and address of an account are never private.
pub fn scope_of(name: &str, scope: &str) -> Option<&'static str> {
    let scope = match scope {
        PRIVATE => PRIVATE,
        LOCAL | "private" => LOCAL,
        FEDERATED | "contacts" => FEDERATED,
        "v2-published" | "public" => "v2-published",
        _ => return None,
    };
    (scope != PRIVATE || !matches!(name, "displayname" | "email")).then_some(scope)
}

#[derive(sqlx::FromRow)]
struct Row {
    field: String,
    value: Option<String>,
    scope: Option<String>,
    visibility: Option<String>,
}

/// The row that holds an account's further addresses, one per line. They are
/// shown, and nothing else: nobody has confirmed them.
const ADDITIONAL_MAIL: &str = "additional_mail";

/// Add an address to an account's further ones; `false`: it has it.
pub async fn add_mail(pool: &PgPool, user: Uuid, email: &str) -> Result<bool, sqlx::Error> {
    sqlx::query(
        "INSERT INTO inplace.nc_profile_fields AS f (user_id, field, value) VALUES ($1, $2, $3)
         ON CONFLICT (user_id, field) DO UPDATE
            SET value = concat_ws(E'\\n', nullif(f.value, ''), EXCLUDED.value)
          WHERE EXCLUDED.value <> ALL (string_to_array(coalesce(f.value, ''), E'\\n'))",
    )
    .bind(user)
    .bind(ADDITIONAL_MAIL)
    .bind(email)
    .execute(pool)
    .await
    .map(|done| done.rows_affected() > 0)
}

pub async fn remove_mail(pool: &PgPool, user: Uuid, email: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE inplace.nc_profile_fields
            SET value = array_to_string(
                    array_remove(string_to_array(value, E'\\n'), $3), E'\\n')
          WHERE user_id = $1 AND field = $2",
    )
    .bind(user)
    .bind(ADDITIONAL_MAIL)
    .bind(email)
    .execute(pool)
    .await
    .map(|_| ())
}

/// What an account says about itself.
#[derive(Default)]
pub struct Profile(HashMap<String, Row>);

impl Profile {
    pub async fn load(pool: &PgPool, user: Uuid) -> Result<Self, sqlx::Error> {
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT field, value, scope, visibility
               FROM inplace.nc_profile_fields WHERE user_id = $1",
        )
        .bind(user)
        .fetch_all(pool)
        .await?;
        Ok(Self(
            rows.into_iter().map(|r| (r.field.clone(), r)).collect(),
        ))
    }

    pub fn value(&self, field: &str) -> &str {
        let otherwise = match field {
            "profile_enabled" if on_by_default() => "1",
            "profile_enabled" => "0",
            _ => "",
        };
        self.0
            .get(field)
            .and_then(|r| r.value.as_deref())
            .unwrap_or(otherwise)
    }

    /// Further addresses, in the order they were given.
    pub fn additional_mails(&self) -> impl Iterator<Item = &str> {
        self.value(ADDITIONAL_MAIL).lines()
    }

    pub fn scope<'a>(&'a self, field: &'a Field) -> &'a str {
        self.0
            .get(field.name)
            .and_then(|r| r.scope.as_deref())
            .unwrap_or(field.scope)
    }

    pub fn visibility(&self, field: &Field) -> Visibility {
        self.0
            .get(field.name)
            .and_then(|r| r.visibility.as_deref())
            .map(Visibility::read)
            .or(field.visibility)
            .unwrap_or(Visibility::Hide)
    }

    /// Whether there is a profile page at all.
    pub fn is_on(&self) -> bool {
        on_here()
            && match self
                .0
                .get("profile_enabled")
                .and_then(|r| r.value.as_deref())
            {
                Some(value) => matches!(value, "1" | "true"),
                None => on_by_default(),
            }
    }

    /// Whether the profile page shows this field to `viewer`.
    pub fn shows(&self, name: &str, viewer: Viewer) -> bool {
        field_of(name).is_some_and(|f| {
            let visible = match self.visibility(f) {
                Visibility::Show => true,
                Visibility::ShowUsersOnly => viewer != Viewer::Visitor,
                Visibility::Hide => false,
            };
            visible && (viewer == Viewer::Own || self.scope(f) != PRIVATE)
        })
    }

    pub fn zone(&self) -> Tz {
        self.value("timezone").parse().unwrap_or(Tz::UTC)
    }

    /// Seconds the clock of the account is ahead of UTC now.
    pub fn clock(&self) -> i32 {
        Utc::now()
            .with_timezone(&self.zone())
            .offset()
            .fix()
            .local_minus_utc()
    }
}

/// Change one thing about a field of `user`.
pub enum Change<'a> {
    Value(&'a str),
    Scope(&'static str),
    Visibility(Visibility),
}

pub async fn save(
    db: impl sqlx::PgExecutor<'_>,
    user: Uuid,
    field: &str,
    change: Change<'_>,
) -> Result<(), sqlx::Error> {
    let (value, scope, visibility) = match change {
        Change::Value(v) => (Some(v), None, None),
        Change::Scope(s) => (None, Some(s), None),
        Change::Visibility(v) => (None, None, Some(v.name())),
    };
    sqlx::query(
        "INSERT INTO inplace.nc_profile_fields AS f (user_id, field, value, scope, visibility)
         VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (user_id, field) DO UPDATE SET
             value = COALESCE(EXCLUDED.value, f.value),
             scope = COALESCE(EXCLUDED.scope, f.scope),
             visibility = COALESCE(EXCLUDED.visibility, f.visibility)",
    )
    .bind(user)
    .bind(field)
    .bind(value)
    .bind(scope)
    .bind(visibility)
    .execute(db)
    .await
    .map(|_| ())
}

/// A field as Nextcloud has it stored, for the importer.
#[derive(Debug, Default, Clone)]
pub struct Stored<'a> {
    /// The name in `oc_accounts.data` and `oc_profile_config.config`.
    pub field: &'a str,
    pub value: Option<&'a str>,
    pub scope: Option<&'a str>,
    pub visibility: Option<&'a str>,
}

/// Replace the whole profile of `user` by `fields`. What Nextcloud's own
/// checks would refuse, or is kept elsewhere here, is left out; the names of
/// the fields that lost something come back.
pub async fn replace(
    tx: &mut sqlx::PgConnection,
    user: Uuid,
    fields: &[Stored<'_>],
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query("DELETE FROM inplace.nc_profile_fields WHERE user_id = $1")
        .bind(user)
        .execute(&mut *tx)
        .await?;
    let mut lost = Vec::new();
    for given in fields {
        let Some(field) = field_of(given.field) else {
            lost.push(given.field.to_owned());
            continue;
        };
        let mut left_out = false;
        if let Some(value) = given.value.filter(|_| field.kept) {
            match cleaned(field.name, value) {
                Some(value) => save(&mut *tx, user, field.name, Change::Value(&value)).await?,
                None => left_out = true,
            }
        }
        if let Some(scope) = given.scope {
            match scope_of(field.name, scope) {
                Some(scope) => save(&mut *tx, user, field.name, Change::Scope(scope)).await?,
                None => left_out = true,
            }
        }
        if let Some(word) = given.visibility {
            let visibility = Visibility::read(word);
            save(&mut *tx, user, field.name, Change::Visibility(visibility)).await?;
        }
        if left_out {
            lost.push(field.name.to_owned());
        }
    }
    Ok(lost)
}

/// A way to reach someone, as a link.
pub struct Link {
    pub id: &'static str,
    /// Of Nextcloud's pictures `core/img/actions/`.
    pub icon: &'static str,
    pub title: String,
    pub target: String,
}

/// The links of the profile page, in Nextcloud's order, titled in `language`.
pub fn links(profile: &Profile, email: Option<&str>, viewer: Viewer, language: &str) -> Vec<Link> {
    let say = |english, hole, value: &str| phrase(language, english).replace(hole, value);
    let link = |id, icon, title, target| Link {
        id,
        icon,
        title,
        target,
    };
    let all = [
        ("email", email.unwrap_or_default()),
        ("phone", profile.value("phone")),
        ("website", profile.value("website")),
        ("twitter", profile.value("twitter")),
        ("fediverse", profile.value("fediverse")),
        ("bluesky", profile.value("bluesky")),
    ];
    all.into_iter()
        .filter(|(id, v)| !v.is_empty() && profile.shows(id, viewer))
        .filter_map(|(id, v)| {
            Some(match id {
                "email" => link(
                    id,
                    "mail-outline",
                    say("Mail {to}", "{to}", v),
                    format!("mailto:{v}"),
                ),
                "phone" => link(
                    id,
                    "phone-outline",
                    say("Call {number}", "{number}", v),
                    format!("tel:{v}"),
                ),
                "website" => link(id, "timezone", say("Visit {url}", "{url}", v), v.to_owned()),
                "twitter" => link(
                    id,
                    "twitter",
                    say("View {name} on Twitter", "{name}", &format!("@{v}")),
                    format!("https://twitter.com/{v}"),
                ),
                "bluesky" => link(
                    id,
                    "bluesky",
                    say("View {name} on Bluesky", "{name}", v),
                    format!("https://bsky.app/profile/{v}"),
                ),
                _ => {
                    let (name, host) = v.split_once('@')?;
                    link(
                        id,
                        "mastodon",
                        say("View {name} on the fediverse", "{name}", &format!("@{v}")),
                        format!("https://{host}/@{name}"),
                    )
                }
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Value and what the reference keeps of it.
    #[test]
    fn values_are_kept_and_refused_as_on_the_reference() {
        for (field, value, kept) in [
            ("phone", "+49 151 12345678", Some("+4915112345678")),
            ("phone", "015112345678", None),
            ("phone", "00491511234567", None),
            ("phone", "+1", None),
            ("phone", "abc", None),
            ("website", "http://x.y/z", Some("http://x.y/z")),
            (
                "website",
                "https://bob.example",
                Some("https://bob.example"),
            ),
            ("website", "bob.example", None),
            ("website", "x y", None),
            ("website", "javascript:alert(1)", None),
            ("website", "ftp://a.b", None),
            ("twitter", "@bob_t", Some("bob_t")),
            ("twitter", "https://twitter.com/x", None),
            ("twitter", "toolongtoolongtoolong", None),
            ("twitter", "ab.c", None),
            ("bluesky", "bob.bsky.social", Some("bob.bsky.social")),
            ("bluesky", "bob", Some("bob")),
            ("bluesky", "@bob.bsky.social", None),
            ("bluesky", "...", None),
            ("fediverse", "zz", None),
            ("fediverse", "bob@localhost", None),
            ("timezone", "Europe/Berlin", Some("Europe/Berlin")),
            ("timezone", "Mars/X", None),
            ("role", " pad ", Some(" pad ")),
            ("phone", "", Some("")),
        ] {
            assert_eq!(cleaned(field, value).as_deref(), kept, "{field} {value}");
        }
        assert!(cleaned("biography", &"ü".repeat(2048)).is_some());
        assert!(cleaned("biography", &"ü".repeat(2049)).is_none());
        // Without asking the other server, which the reference could not.
        assert_eq!(
            cleaned("fediverse", "@bob@social.example").as_deref(),
            Some("bob@social.example")
        );
    }

    #[test]
    fn scopes_have_older_names_and_a_name_is_never_private() {
        assert_eq!(scope_of("phone", "private"), Some("v2-local"));
        assert_eq!(scope_of("phone", "contacts"), Some("v2-federated"));
        assert_eq!(scope_of("phone", "v2-private"), Some("v2-private"));
        assert_eq!(scope_of("displayname", "v2-private"), None);
        assert_eq!(scope_of("email", "v2-private"), None);
        assert_eq!(scope_of("phone", "zz"), None);
    }

    fn profile(rows: &[(&str, &str, Option<&str>, Option<&str>)]) -> Profile {
        let row = |(field, value, scope, visibility): &(&str, &str, Option<&str>, Option<&str>)| {
            let row = Row {
                field: (*field).into(),
                value: Some((*value).into()),
                scope: scope.map(Into::into),
                visibility: visibility.map(Into::into),
            };
            (row.field.clone(), row)
        };
        Profile(rows.iter().map(row).collect())
    }

    #[test]
    fn hidden_is_hidden_from_all_and_private_from_others() {
        let p = profile(&[
            ("phone", "+4915112345678", Some("v2-private"), None),
            ("website", "https://b.example", None, Some("hide")),
            ("twitter", "bob_t", None, Some("a word of the future")),
            ("bluesky", "bob", None, None),
        ]);
        let ids = |viewer| -> Vec<&str> {
            links(&p, Some("b@b.example"), viewer, "en")
                .iter()
                .map(|l| l.id)
                .collect()
        };
        assert_eq!(ids(Viewer::User), ["email", "bluesky"]);
        assert_eq!(ids(Viewer::Own), ["email", "phone", "bluesky"]);
        // The address starts as "people with an account".
        assert_eq!(ids(Viewer::Visitor), ["bluesky"]);
        // Regression: the titles were English whatever the reader's language,
        // and the fediverse came last and without its first "@".
        let p = profile(&[
            ("fediverse", "b@m.example", None, None),
            ("bluesky", "b.bsky.social", None, None),
        ]);
        let titles: Vec<_> = links(&p, None, Viewer::Own, "de")
            .into_iter()
            .map(|l| l.title)
            .collect();
        assert_eq!(
            titles,
            [
                "Zeige @b@m.example auf dem Fediverse",
                "b.bsky.social auf Bluesky anzeigen"
            ]
        );
        assert!(p.is_on() && !profile(&[("profile_enabled", "0", None, None)]).is_on());
    }
}
