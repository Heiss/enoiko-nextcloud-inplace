//! Which language an account's Nextcloud clients are answered in.
//!
//! Nextcloud answers in the language the person chose, or else in the first
//! one of `Accept-Language` it has; the names it gives to the collections it
//! makes itself (`Personal`, `Contacts`, …) are translated on the way out,
//! as long as nobody renamed them. Measured on the 35.0.4 reference; the
//! names in `names.tsv` are its answers.
//!
//! The choice is upstream's `auth.users.preferred_locale`. Decision:
//! `inplace/docs/decisions/nc-language.md`.

use axum::http::{HeaderMap, header};
use sqlx::PgPool;
use uuid::Uuid;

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

/// The language to answer this account in, as Nextcloud's code.
pub async fn of(pool: Option<&PgPool>, user: Uuid, headers: &HeaderMap) -> &'static str {
    let own: Option<String> = match pool {
        Some(pool) => sqlx::query_scalar("SELECT preferred_locale FROM auth.users WHERE id = $1")
            .bind(user)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten()
            .flatten(),
        None => None,
    };
    choose(own.as_deref(), headers)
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
pub fn preferred_locale(nextcloud: &str) -> Option<String> {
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
