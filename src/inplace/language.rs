//! Which language an account's Nextcloud clients are answered in.
//!
//! Nextcloud answers in the language the person chose, or else in the first
//! one of `Accept-Language` it has; the names it gives to the collections it
//! makes itself (`Personal`, `Contacts`, …) are translated on the way out,
//! as long as nobody renamed them. Measured on the 35.0.4 reference; the
//! names in `names.tsv` and the sentences in `phrases.json` are its answers.
//!
//! The choice is upstream's `auth.users.preferred_locale`; which regional
//! form of it the importer found is kept beside it. Decision:
//! `inplace/docs/decisions/nc-language.md`.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::{HeaderMap, header};
use chrono::{NaiveTime, Timelike};
use serde::Deserialize;
use sqlx::PgPool;
use uuid::Uuid;

use crate::common::di::AppState;
use crate::interfaces::middleware::auth::{AuthError, AuthUser};

const ENGLISH: &str = "en";

/// Language, then its names in the order of [`Name`]. What is missing here
/// Nextcloud leaves in English.
const NAMES: &str = include_str!("names.tsv");

/// The collections Nextcloud makes for every account.
#[derive(Clone, Copy)]
pub enum Name {
    Personal,
    Birthdays,
    Contacts,
    Accounts,
    Recent,
}

impl Name {
    pub const fn english(self) -> &'static str {
        match self {
            Name::Personal => "Personal",
            Name::Birthdays => "Contact birthdays",
            Name::Contacts => "Contacts",
            Name::Accounts => "Accounts",
            Name::Recent => "Recently contacted",
        }
    }
}

fn languages() -> impl Iterator<Item = &'static str> {
    NAMES
        .lines()
        .filter_map(|l| l.split('\t').next())
        .chain([ENGLISH, "en_GB"])
}

/// Nextcloud's code (`de`, `zh_TW`) for a language tag.
fn known(tag: &str) -> Option<&'static str> {
    let tag = tag.replace('-', "_").to_ascii_lowercase();
    let primary = tag.split('_').next().unwrap_or_default();
    languages()
        .find(|l| l.eq_ignore_ascii_case(&tag))
        .or_else(|| languages().find(|l| *l == primary))
        .or_else(|| languages().find(|l| l.split('_').next() == Some(primary)))
}

fn choose(own: Option<&str>, headers: &HeaderMap) -> &'static str {
    if let Some(l) = own.and_then(known) {
        return l;
    }
    headers
        .get(header::ACCEPT_LANGUAGE)
        .and_then(|v| v.to_str().ok())
        // In the order they are written: Nextcloud does not look at `q`.
        .and_then(|v| {
            v.split(',')
                .find_map(|t| known(t.split(';').next()?.trim()))
        })
        .unwrap_or(ENGLISH)
}

/// The language of a request without an account.
pub fn asked(headers: &HeaderMap) -> &'static str {
    choose(None, headers)
}

/// The language to answer this account in, as Nextcloud's code.
pub async fn of(pool: Option<&PgPool>, user: Uuid, headers: &HeaderMap) -> &'static str {
    let own: Option<(Option<String>, Option<String>)> = match pool {
        Some(pool) => sqlx::query_as(
            "SELECT u.preferred_locale, l.code FROM auth.users u
               LEFT JOIN inplace.nc_languages l ON l.user_id = u.id
              WHERE u.id = $1",
        )
        .bind(user)
        .fetch_optional(pool)
        .await
        .unwrap_or_else(|e| {
            tracing::warn!(target: "oxicloud::inplace", error = %e, "reading the language failed");
            None
        }),
        None => None,
    };
    let (locale, code) = own.unwrap_or_default();
    choose(chosen(locale, code).as_deref(), headers)
}

/// The account's choice: Nextcloud's code while it still is a form of the
/// language chosen in Enoiko, which may have changed since.
fn chosen(locale: Option<String>, code: Option<String>) -> Option<String> {
    match code {
        Some(c) if locale.is_some() && preferred_locale(&c) == locale => Some(c),
        _ => locale,
    }
}

/// Take over the language an account chose in Nextcloud.
pub async fn adopt(pool: &PgPool, user: Uuid, code: &str) -> Result<(), sqlx::Error> {
    let Some(locale) = preferred_locale(code) else {
        return Ok(());
    };
    let mut tx = pool.begin().await?;
    sqlx::query("UPDATE auth.users SET preferred_locale = $2 WHERE id = $1")
        .bind(user)
        .bind(locale)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO inplace.nc_languages (user_id, code) VALUES ($1, $2)
         ON CONFLICT (user_id) DO UPDATE SET code = excluded.code",
    )
    .bind(user)
    .bind(code)
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

/// The language of the signed-in account's request, as an extractor.
#[derive(Clone, Copy, Debug)]
pub struct Language(pub &'static str);

impl FromRequestParts<Arc<AppState>> for Language {
    type Rejection = AuthError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        let user = AuthUser::from_request_parts(parts, state).await?;
        Ok(Self(
            of(state.db_pool.as_deref(), user.id, &parts.headers).await,
        ))
    }
}

/// English, then language, then the translation. What is missing here
/// Nextcloud leaves in English.
#[derive(Deserialize)]
struct Phrases {
    phrases: HashMap<String, HashMap<String, String>>,
    /// English plural with `{n}`, then language, then its forms.
    counts: HashMap<String, HashMap<String, Vec<Form>>>,
}

/// A wording and the numbers it is for; the form without any is for the rest.
#[derive(Deserialize)]
struct Form(String, Vec<i64>);

static PHRASES: LazyLock<Phrases> = LazyLock::new(|| {
    serde_json::from_str(include_str!("phrases.json")).expect("phrases.json is checked by a test")
});

/// `english` in `language`, its `{placeholders}` kept.
pub fn phrase<'a>(language: &str, english: &'a str) -> &'a str {
    PHRASES
        .phrases
        .get(english)
        .and_then(|t| t.get(language))
        .map_or(english, String::as_str)
}

/// A time of day the way `language` writes it, as Nextcloud does it.
pub fn time_of_day(language: &str, time: NaiveTime) -> String {
    let halves = |am, pm| if time.hour() < 12 { am } else { pm };
    let pattern = match language {
        "ar" => halves("%-I:%M ص", "%-I:%M م"),
        "ca" | "cs" | "es" | "es_MX" | "hu" | "ja" | "sk" => "%-H:%M",
        "da" => "%H.%M",
        "de" | "de_DE" | "en_GB" | "fr" | "hr" | "it" | "nb" | "nl" | "pl" | "pt_BR" | "pt_PT"
        | "ro" | "ru" | "sl" | "sr" | "sv" | "tr" | "uk" | "vi" => "%H:%M",
        "el" => halves("%-I:%M\u{202f}π.μ.", "%-I:%M\u{202f}μ.μ."),
        "fi" => "%-H.%M",
        "ko" => "%p %-I:%M",
        _ => "%-I:%M\u{202f}%p",
    };
    time.format(pattern).to_string()
}

/// `n` counted in `language`; `english` is the plural with `{n}` in it.
/// `None` where Nextcloud leaves it in English.
pub fn counted(language: &str, english: &str, n: i64) -> Option<String> {
    let forms = PHRASES.counts.get(english)?.get(language)?;
    let Form(text, _) = forms
        .iter()
        .find(|f| f.1.contains(&n))
        .or_else(|| forms.iter().find(|f| f.1.is_empty()))?;
    Some(text.replace("{n}", &n.to_string()))
}

pub fn name(language: &str, name: Name) -> &'static str {
    NAMES
        .lines()
        .find_map(|l| l.strip_prefix(language)?.strip_prefix('\t'))
        .and_then(|names| names.split('\t').nth(name as usize))
        .unwrap_or(name.english())
}

/// `stored` as its owner sees it: translated while it is still the name
/// Nextcloud gave the collection.
pub fn shown(language: &str, stored: &str, given: Name) -> String {
    if stored == given.english() {
        name(language, given).to_owned()
    } else {
        stored.to_owned()
    }
}

/// `auth.users.preferred_locale` for one of Nextcloud's codes. Enoiko tells
/// only Chinese apart by region.
fn preferred_locale(nextcloud: &str) -> Option<String> {
    let primary = nextcloud.split(['_', '-']).next()?.to_ascii_lowercase();
    if !(2..=3).contains(&primary.len()) || !primary.bytes().all(|b| b.is_ascii_lowercase()) {
        return None;
    }
    Some(match nextcloud {
        "zh_TW" | "zh_HK" => "zh-tw".into(),
        _ => primary,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_whole_and_translated_only_while_untouched() {
        for l in NAMES.lines() {
            assert_eq!(l.split('\t').count(), 6, "{l}");
        }
        assert_eq!(shown("de", "Personal", Name::Personal), "Persönlich");
        assert_eq!(shown("de", "Mein", Name::Personal), "Mein");
        // A name of another collection is somebody's choice.
        assert_eq!(shown("de", "Contacts", Name::Personal), "Contacts");
        assert_eq!(name("zh_TW", Name::Recent), "最近聯絡");
        assert_eq!(name("en", Name::Birthdays), "Contact birthdays");
    }

    // Every activity, notification and dashboard text was English whatever
    // the account's language. A translation that lost a placeholder would
    // show it without the file or the person.
    #[test]
    fn phrases_keep_their_placeholders() {
        let holes = |s: &str| {
            let mut v: Vec<String> = s
                .split('{')
                .skip(1)
                .filter_map(|p| Some(p.split_once('}')?.0.to_owned()))
                .collect();
            v.sort();
            v
        };
        for (english, by) in &PHRASES.phrases {
            for (language, text) in by {
                assert!(known(language).is_some(), "{language}");
                assert_eq!(holes(english), holes(text), "{english} in {language}");
            }
        }
        for (english, by) in &PHRASES.counts {
            assert_eq!(holes(english), ["n"]);
            for (language, forms) in by {
                let rest = forms.iter().filter(|f| f.1.is_empty()).count();
                assert_eq!(rest, 1, "{english} in {language}");
            }
        }
        assert_eq!(
            phrase("de", "You created {file}"),
            "Du hast {file} erstellt"
        );
        assert_eq!(phrase("de", "unheard of"), "unheard of");
        let ru = |n| counted("ru", "in {n} days", n).unwrap();
        assert_eq!(
            [ru(2), ru(5), ru(21)],
            ["через 2 дня", "через 5 дней", "через 21 день"]
        );
        assert_eq!(counted("en", "in {n} days", 2), None);
    }

    #[test]
    fn times_are_written_like_nextclouds() {
        let at = |l, h| time_of_day(l, NaiveTime::from_hms_opt(h, 31, 0).unwrap());
        for (language, morning, afternoon) in [
            ("en", "4:31\u{202f}AM", "1:31\u{202f}PM"),
            ("de", "04:31", "13:31"),
            ("es", "4:31", "13:31"),
            ("ar", "4:31 ص", "1:31 م"),
            ("ko", "AM 4:31", "PM 1:31"),
        ] {
            assert_eq!([at(language, 4), at(language, 13)], [morning, afternoon]);
        }
    }

    #[test]
    fn the_accounts_choice_wins_over_the_clients() {
        let mut h = HeaderMap::new();
        assert_eq!(choose(None, &h), "en");
        h.insert(
            header::ACCEPT_LANGUAGE,
            "xx,de-AT;q=0.5, fr;q=0.8".parse().unwrap(),
        );
        assert_eq!(choose(None, &h), "de");
        assert_eq!(choose(Some("zh-tw"), &h), "zh_TW");
        assert_eq!(choose(Some("en"), &h), "en");
    }

    // Regression: `de_DE` became `de`, and people Nextcloud called "Sie"
    // were called "du" after the move.
    #[test]
    fn the_regional_form_lasts_until_another_language_is_chosen() {
        let s = |v: &str| Some(v.to_owned());
        assert_eq!(chosen(s("de"), s("de_DE")), s("de_DE"));
        assert_eq!(chosen(s("fr"), s("de_DE")), s("fr"));
        assert_eq!(chosen(None, s("de_DE")), None);
        assert_eq!(chosen(s("de"), None), s("de"));
    }

    #[test]
    fn nextclouds_languages_fit_enoikos_column() {
        for (nc, ours) in [
            ("de_DE", "de"),
            ("zh_TW", "zh-tw"),
            ("zh_CN", "zh"),
            ("pt_BR", "pt"),
        ] {
            assert_eq!(preferred_locale(nc).as_deref(), Some(ours));
        }
        assert_eq!(preferred_locale("'; --"), None);
    }
}
