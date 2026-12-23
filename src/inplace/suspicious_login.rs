//! Nextcloud's suspicious_login app: tell an account about a sign-in from
//! somewhere it has not signed in from before. Decision
//! `inplace/docs/decisions/nc-suspicious-login.md`.
//!
//! Kept from Nextcloud (13.0.0, measured and read):
//!
//! * only interactive sign-ins are judged (password, OPAQUE, magic link,
//!   OIDC), never app passwords or tokens; every sign-in feeds the history;
//! * nothing is judged before there is history older than seven days
//!   (Nextcloud: no trained model yet), and history counts sixty days;
//! * a suspicious sign-in is recorded, then the account gets a
//!   notification and a mail, unless the same address was reported in
//!   the last seven days, more than ten were in two days or more than
//!   three in the last hour;
//! * the notification's words and its "Open iplookup.flagfox.net" action,
//!   and that it is not shown to a request from the suspicious address.
//!
//! Nextcloud's judge is a neural network trained per instance; this one
//! is a rule a person can check: an address is suspicious when its
//! network (IPv4 /16, IPv6 /32) is in none of the account's sign-ins and
//! sessions between sixty and seven days ago (the last week is not learnt
//! yet, as with Nextcloud's daily training). The words say "classified as
//! suspicious", without Nextcloud's "by an AI model", which would be
//! untrue here.
//!
//! Sign-ins reach this module through a trigger on `auth.sessions` that
//! queues each new token family (layer schema step 23), so no upstream
//! login path needs a hook, and a sign-in by any door is judged.

use std::net::{IpAddr, SocketAddr};

use axum::http::HeaderMap;
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::application::ports::email_sender::EmailMessage;
use crate::common::di::AppState;
use crate::domain::entities::notification::NewNotification;
use crate::inplace::language::{self, phrase};

/// `kind` of the notification.
pub const KIND: &str = "nc_suspicious_login";

/// Session origins of an interactive sign-in, which Nextcloud judges.
const JUDGED: &[&str] = &["password", "opaque", "magic_link", "oidc"];
/// Nextcloud's `TrainingDataConfig::default()`: sixty days of history,
/// the last seven of which a model has not learnt yet.
const MAX_AGE_DAYS: i64 = 60;
const THRESHOLD_DAYS: i64 = 7;

/// Nextcloud's `NotificationState`.
const SENT: i16 = 1;
const NOT_SENT_DUPLICATE: i16 = 2;
const NOT_SENT_PEAK_TWO_DAYS: i16 = 3;
const NOT_SENT_PEAK_ONE_HOUR: i16 = 4;

const LOOKUP: &str = "iplookup.flagfox.net";
/// The action that leads there.
pub const OPEN: &str = "Open iplookup.flagfox.net ↗";

/// The address a session column holds, with or without a port.
pub fn parse_ip(raw: &str) -> Option<IpAddr> {
    let raw = raw.trim();
    raw.parse::<IpAddr>()
        .ok()
        .or_else(|| raw.parse::<SocketAddr>().ok().map(|s| s.ip()))
        .map(|ip| match ip {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
            v4 => v4,
        })
}

/// The network an address is judged by: IPv4 /16, IPv6 /32. Wide on
/// purpose: home and mobile providers hand out new addresses within
/// their blocks every day, and a warning on each would teach people to
/// ignore them.
fn network(ip: IpAddr) -> (u8, u128) {
    match ip {
        IpAddr::V4(v4) => (4, u128::from(u32::from(v4) >> 16)),
        IpAddr::V6(v6) => (6, u128::from(v6) >> 96),
    }
}

/// Whether a sign-in from `ip` is suspicious, given the account's earlier
/// sign-ins and sessions (`(address, when)`, sixty days at most).
///
/// Like Nextcloud's model, only what is older than seven days has been
/// learnt: a network first seen this week is still news, and nothing at
/// all is judged until there is such history. Repeats within the week
/// are kept quiet by the duplicate rule, not by the judgement.
pub fn suspicious(history: &[(String, DateTime<Utc>)], ip: IpAddr, now: DateTime<Utc>) -> bool {
    let mut learnt = history
        .iter()
        .filter(|(_, at)| *at <= now - Duration::days(THRESHOLD_DAYS))
        .peekable();
    if learnt.peek().is_none() {
        return false;
    }
    let net = network(ip);
    !learnt
        .filter_map(|(raw, _)| parse_ip(raw))
        .any(|seen| network(seen) == net)
}

/// The notification line's message, also the mail's body.
pub fn message(language: &str, ip: &str) -> String {
    let detected = phrase(
        language,
        "A new login into your account was detected. The IP address {ip} was classified as \
         suspicious. If this was you, you can ignore this message. Otherwise you should change \
         your password.",
    );
    let more = phrase(
        language,
        "More info about the suspicious IP address available on {link}",
    );
    format!(
        "{} {}",
        detected.replace("{ip}", ip),
        more.replace("{link}", &format!("https://{LOOKUP}"))
    )
}

pub fn lookup_link(ip: &str) -> String {
    format!("https://{LOOKUP}/?ip={ip}")
}

/// Judge every queued sign-in. Returns how many were taken from the queue.
pub async fn drain(state: &AppState, pool: &PgPool) -> Result<usize, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let rows = sqlx::query(
        "SELECT q.session_id, s.user_id, s.created_ip, s.origin, s.family_id
           FROM inplace.nc_login_queue q
           LEFT JOIN auth.sessions s ON s.id = q.session_id
          ORDER BY q.queued_at
          LIMIT 50
          FOR UPDATE OF q SKIP LOCKED",
    )
    .fetch_all(&mut *tx)
    .await?;
    for row in &rows {
        let session: Uuid = row.get("session_id");
        let user: Option<Uuid> = row.get("user_id");
        let ip: Option<String> = row.get("created_ip");
        let origin: Option<String> = row.get("origin");
        let family: Option<Uuid> = row.get("family_id");
        if let (Some(user), Some(ip), Some(origin), Some(family)) = (user, ip, origin, family)
            && let Some(addr) = parse_ip(&ip)
        {
            let addr = addr.to_string();
            if JUDGED.contains(&origin.as_str())
                && judge(pool, user, family, &addr).await?
                && record(pool, user, &addr, session).await? == SENT
            {
                warn(state, pool, user, &addr).await;
            }
            sqlx::query("INSERT INTO inplace.nc_login_addresses (user_id, ip) VALUES ($1, $2)")
                .bind(user)
                .bind(&addr)
                .execute(pool)
                .await?;
        }
        sqlx::query("DELETE FROM inplace.nc_login_queue WHERE session_id = $1")
            .bind(session)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(rows.len())
}

/// The account's history and the verdict.
async fn judge(pool: &PgPool, user: Uuid, family: Uuid, ip: &str) -> Result<bool, sqlx::Error> {
    let history: Vec<(String, DateTime<Utc>)> = sqlx::query_as(
        "SELECT ip, seen_at FROM inplace.nc_login_addresses
          WHERE user_id = $1 AND seen_at > now() - make_interval(days => $3)
         UNION ALL
         SELECT created_ip, created_at FROM auth.sessions
          WHERE user_id = $1 AND family_id <> $2 AND created_ip IS NOT NULL
            AND created_at > now() - make_interval(days => $3)
         UNION ALL
         SELECT last_seen_ip, last_seen_at FROM auth.sessions
          WHERE user_id = $1 AND family_id <> $2 AND last_seen_ip IS NOT NULL
            AND last_seen_at > now() - make_interval(days => $3)",
    )
    .bind(user)
    .bind(family)
    .bind(MAX_AGE_DAYS as i32)
    .fetch_all(pool)
    .await?;
    let Some(addr) = parse_ip(ip) else {
        return Ok(false);
    };
    Ok(suspicious(&history, addr, Utc::now()))
}

/// Record a suspicious sign-in and decide, as Nextcloud does, whether to
/// tell the account. Returns the notification state.
async fn record(pool: &PgPool, user: Uuid, ip: &str, session: Uuid) -> Result<i16, sqlx::Error> {
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO inplace.nc_suspicious_logins (user_id, ip, session_id)
         VALUES ($1, $2, $3) RETURNING id",
    )
    .bind(user)
    .bind(ip)
    .bind(session)
    .fetch_one(pool)
    .await?;
    let (duplicate, two_days, one_hour): (bool, i64, i64) = sqlx::query_as(
        "SELECT
            bool_or(ip = $2 AND id <> $3 AND created_at > now() - make_interval(days => $4)),
            count(*) FILTER (WHERE created_at > now() - interval '2 days'),
            count(*) FILTER (WHERE created_at > now() - interval '1 hour')
           FROM inplace.nc_suspicious_logins WHERE user_id = $1",
    )
    .bind(user)
    .bind(ip)
    .bind(id)
    .bind(THRESHOLD_DAYS as i32)
    .fetch_one(pool)
    .await?;
    let state_of = if duplicate {
        NOT_SENT_DUPLICATE
    } else if two_days > 10 {
        NOT_SENT_PEAK_TWO_DAYS
    } else if one_hour > 3 {
        NOT_SENT_PEAK_ONE_HOUR
    } else {
        SENT
    };
    sqlx::query("UPDATE inplace.nc_suspicious_logins SET notification_state = $2 WHERE id = $1")
        .bind(id)
        .bind(state_of)
        .execute(pool)
        .await?;
    tracing::info!(
        target: "audit",
        event = "suspicious_login.detected",
        reason = match state_of {
            SENT => "notified",
            NOT_SENT_DUPLICATE => "duplicate",
            NOT_SENT_PEAK_TWO_DAYS => "peak_two_days",
            _ => "peak_one_hour",
        },
        user_id = %user,
        ip = %ip,
        "👮🏻‍♂️ sign-in from a network this account has not used before",
    );
    Ok(state_of)
}

/// Notification and mail; a failure of either is logged, not retried
/// (Nextcloud logs and goes on too).
async fn warn(state: &AppState, pool: &PgPool, user: Uuid, ip: &str) {
    if let Some(service) = state.notification_service.as_ref() {
        let new = NewNotification {
            user_id: user,
            kind: KIND.into(),
            payload: json!({ "ip": ip }),
        };
        if let Err(e) = service.create(new).await {
            tracing::warn!(target: "oxicloud::inplace", error = %e,
                "suspicious login: notification not sent");
        }
    }
    let Some(sender) = state.email_sender.as_ref() else {
        return;
    };
    let email: Option<String> =
        match sqlx::query_scalar("SELECT email FROM auth.users WHERE id = $1")
            .bind(user)
            .fetch_optional(pool)
            .await
        {
            Ok(e) => e,
            Err(e) => {
                tracing::warn!(target: "oxicloud::inplace", error = %e,
                    "suspicious login: no mail address");
                None
            }
        };
    let Some(to) = email.filter(|e| e.contains('@')) else {
        return;
    };
    let language = language::of(Some(pool), user, &HeaderMap::new()).await;
    let title = phrase(language, "New login location detected");
    let mail = EmailMessage {
        to,
        subject: title.into(),
        text_body: format!(
            "{title}\n\n{}\n\n{}: {}\n",
            message(language, ip),
            phrase(language, OPEN),
            lookup_link(ip)
        ),
        html_body: None,
    };
    if let Err(e) = sender.send(mail).await {
        tracing::warn!(target: "oxicloud::inplace", error = %e,
            "suspicious login: mail not sent");
    }
}

/// Forget history older than Nextcloud keeps it.
pub async fn expire(pool: &PgPool) -> Result<(), sqlx::Error> {
    for table in ["nc_login_addresses", "nc_suspicious_logins"] {
        let column = if table == "nc_login_addresses" {
            "seen_at"
        } else {
            "created_at"
        };
        sqlx::query(&format!(
            "DELETE FROM inplace.{table} WHERE {column} < now() - make_interval(days => $1)"
        ))
        .bind(MAX_AGE_DAYS as i32)
        .execute(pool)
        .await?;
    }
    Ok(())
}

/// Nextcloud does not show the warning to a request from the suspicious
/// address itself: that may be the intruder.
pub fn hidden_from(payload: &Value, caller_ip: Option<IpAddr>) -> bool {
    let shown_ip = payload.get("ip").and_then(Value::as_str).and_then(parse_ip);
    matches!((shown_ip, caller_ip), (Some(a), Some(b)) if a == b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ago(days: i64) -> DateTime<Utc> {
        Utc::now() - Duration::days(days)
    }

    #[test]
    fn nothing_is_judged_without_a_week_of_history() {
        // Regression guard: Nextcloud warns nobody before its model is
        // trained; warning a new account on every sign-in would teach
        // people to ignore the warning.
        let h = vec![("198.51.100.7".to_owned(), ago(2))];
        assert!(!suspicious(&h, "203.0.113.9".parse().unwrap(), Utc::now()));
    }

    #[test]
    fn a_new_network_is_suspicious_and_a_known_one_is_not() {
        let h = vec![
            ("198.51.100.7".to_owned(), ago(20)),
            ("[2001:db8:aa::1]:443".to_owned(), ago(10)),
            ("192.0.2.1".to_owned(), ago(1)),
        ];
        let now = Utc::now();
        assert!(suspicious(&h, "203.0.113.9".parse().unwrap(), now));
        // Same /16, another address: the provider's next lease.
        assert!(!suspicious(&h, "198.51.3.4".parse().unwrap(), now));
        // Same /32 of IPv6, written with a port in the session column.
        assert!(!suspicious(&h, "2001:db8:ffff::2".parse().unwrap(), now));
        assert!(suspicious(&h, "2001:db9::2".parse().unwrap(), now));
        // Seen only this week: not learnt yet, as on Nextcloud.
        assert!(suspicious(&h, "192.0.2.77".parse().unwrap(), now));
    }

    #[test]
    fn mapped_and_ported_addresses_read_as_their_address() {
        assert_eq!(parse_ip("::ffff:203.0.113.9"), "203.0.113.9".parse().ok());
        assert_eq!(parse_ip("203.0.113.9:5555"), "203.0.113.9".parse().ok());
        assert_eq!(parse_ip("unknown"), None);
    }

    #[test]
    fn the_warning_is_hidden_from_the_suspicious_address_only() {
        let p = json!({ "ip": "203.0.113.9" });
        assert!(hidden_from(&p, "203.0.113.9".parse().ok()));
        assert!(!hidden_from(&p, "198.51.100.7".parse().ok()));
        assert!(!hidden_from(&p, None));
    }
}
