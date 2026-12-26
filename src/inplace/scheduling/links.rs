//! The links in an invitation's mail, for people without an account:
//! `/apps/dav/invitation/accept/<token>` and the like, at Nextcloud's
//! addresses and with its words. A token stands for one attendee of one
//! event; the importer brings Nextcloud's over with [`store`].

use std::sync::Arc;

use axum::Router;
use axum::extract::{Form, Path, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use sqlx::PgPool;
use uuid::Uuid;

use super::itip::{Answer, Message};
use super::mail;
use crate::common::di::AppState;
use crate::inplace::dav::xml::escape;
use crate::inplace::language::{self, phrase};

const STYLE: &str = "
:root{color-scheme:light dark}
body{margin:0 auto;padding:2rem 1rem;max-width:26rem;font-family:system-ui,sans-serif}
h1{font-size:1.25rem}
fieldset{margin:0 0 1rem;padding:0;border:0}
label{display:block;padding:.35rem 0}
input[type=submit]{padding:.5rem 1.25rem;font:inherit}";

const POLICY: &str = "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; \
     form-action 'self'; frame-ancestors 'none'";

pub fn routes() -> Router<Arc<AppState>> {
    let mut out = Router::new();
    for front in ["", "/index.php"] {
        let at = |what: &str| format!("{front}/apps/dav/invitation/{what}/{{token}}");
        out = out
            .route(&at("accept"), get(accept))
            .route(&at("decline"), get(decline))
            .route(&at("moreOptions"), get(ask).post(answer));
    }
    out
}

/// The token of an invitation; the same one for every mail about it.
pub(super) async fn token(
    pool: &PgPool,
    organizer: Uuid,
    uid: &str,
    message: &Message,
) -> Result<String, sqlx::Error> {
    let ends = mail::end_of(&message.object);
    let who = message.to.who();
    let kept: Option<String> = sqlx::query_scalar(
        "UPDATE inplace.nc_invitations SET expires_at = $4
          WHERE token = (SELECT token FROM inplace.nc_invitations
                          WHERE organizer_id = $1 AND ical_uid = $2 AND attendee = $3
                            AND occurrence IS NULL
                          ORDER BY token LIMIT 1)
          RETURNING token",
    )
    .bind(organizer)
    .bind(uid)
    .bind(&who)
    .bind(ends)
    .fetch_optional(pool)
    .await?;
    if let Some(kept) = kept {
        return Ok(kept);
    }
    let token = crate::inplace::oauth2::random_alnum(60);
    store(pool, &token, organizer, uid, &who, None, ends).await?;
    sqlx::query("DELETE FROM inplace.nc_invitations WHERE expires_at < now()")
        .execute(pool)
        .await?;
    Ok(token)
}

/// Keep a token (`oc_calendar_invitations`): `attendee` as in the event,
/// `mailto:` included; `occurrence` is the `RECURRENCE-ID` as written.
pub async fn store(
    pool: &PgPool,
    token: &str,
    organizer: Uuid,
    uid: &str,
    attendee: &str,
    occurrence: Option<&str>,
    expires: Option<DateTime<Utc>>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO inplace.nc_invitations
                (token, organizer_id, ical_uid, attendee, occurrence, expires_at)
         VALUES ($1, $2, $3, lower($4), $5, $6) ON CONFLICT (token) DO NOTHING",
    )
    .bind(token)
    .bind(organizer)
    .bind(uid)
    .bind(attendee)
    .bind(occurrence)
    .bind(expires)
    .execute(pool)
    .await
    .map(|_| ())
}

fn page(content: &str) -> Response {
    let html = format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <meta name=\"robots\" content=\"noindex\"><title>Nextcloud</title>\
         <style>{STYLE}</style></head><body>{content}</body></html>"
    );
    let mut r = Html(html).into_response();
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(POLICY),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

async fn accept(
    State(state): State<Arc<AppState>>,
    Path(token): Path<String>,
    headers: HeaderMap,
) -> Response {
    enter(&state, &token, Some("ACCEPTED"), &headers).await
}

async fn decline(
    State(state): State<Arc<AppState>>,
    Path(token): Path<String>,
    headers: HeaderMap,
) -> Response {
    enter(&state, &token, Some("DECLINED"), &headers).await
}

async fn ask(headers: HeaderMap) -> Response {
    let l = language::asked(&headers);
    let choice = |value: &str, text: &str, on: &str| {
        format!(
            "<label><input type=\"radio\" name=\"partStat\" value=\"{value}\"{on}> {}</label>",
            escape(phrase(l, text))
        )
    };
    page(&format!(
        "<form method=\"post\"><fieldset><h1>{}</h1>{}{}{}</fieldset>\
         <input type=\"submit\" value=\"{}\"></form>",
        escape(phrase(l, "Are you accepting the invitation?")),
        choice("ACCEPTED", "Accept", " checked"),
        choice("TENTATIVE", "Tentative", ""),
        choice("DECLINED", "Decline", ""),
        escape(phrase(l, "Save")),
    ))
}

#[derive(Deserialize)]
struct Chosen {
    #[serde(rename = "partStat")]
    status: Option<String>,
}

async fn answer(
    State(state): State<Arc<AppState>>,
    Path(token): Path<String>,
    headers: HeaderMap,
    Form(chosen): Form<Chosen>,
) -> Response {
    let status = chosen
        .status
        .as_deref()
        .filter(|s| ["ACCEPTED", "TENTATIVE", "DECLINED"].contains(s));
    enter(&state, &token, status, &headers).await
}

async fn enter(
    state: &AppState,
    token: &str,
    status: Option<&str>,
    headers: &HeaderMap,
) -> Response {
    let done = match status {
        Some(status) => try_enter(state, token, status).await,
        None => Ok(false),
    };
    let entered = matches!(done, Ok(true));
    let text = match done {
        Ok(true) => "Your attendance was updated successfully.",
        Ok(false) => {
            tracing::info!(
                target: "audit",
                event = "nc_invitation.answer_rejected",
                reason = "unknown_or_over",
                "👮🏻‍♂️ answer by an invitation's link refused",
            );
            "There was an error updating your attendance status."
        }
        Err(e) => {
            tracing::warn!(target: "oxicloud::inplace", error = %e, "an answer by link was not entered");
            "There was an error updating your attendance status."
        }
    };
    let l = language::asked(headers);
    let mut content = format!("<p>{}</p>", escape(phrase(l, text)));
    if !entered {
        content.push_str(&format!(
            "<p>{}</p>",
            escape(phrase(l, "Please contact the organizer directly."))
        ));
    }
    page(&content)
}

async fn try_enter(state: &AppState, token: &str, status: &str) -> Result<bool, super::Failure> {
    let Some(pool) = state.db_pool.as_deref() else {
        return Ok(false);
    };
    let row: Option<(Uuid, String, String, Option<String>)> = sqlx::query_as(
        "SELECT organizer_id, ical_uid, attendee, occurrence FROM inplace.nc_invitations
          WHERE token = $1 AND (expires_at IS NULL OR expires_at > now())",
    )
    .bind(token)
    .fetch_optional(pool)
    .await
    .map_err(super::broken)?;
    let Some((organizer, uid, who, occurrence)) = row else {
        return Ok(false);
    };
    let _alone = super::alone(&uid).await;
    let answers = [Answer {
        occurrence: occurrence.map(|o| super::ics::Line::new("RECURRENCE-ID", o)),
        status: status.to_owned(),
    }];
    if !super::enter(state, pool, organizer, &uid, &who, &answers).await? {
        return Ok(false);
    }
    // Somebody with an account here answered by the mail: their own copy too.
    if let Some(account) = super::Account::of(pool, &who)
        .await
        .map_err(super::broken)?
        && let Some((calendar, mut copy)) = super::copy_of(pool, account.id, &uid)
            .await
            .map_err(super::broken)?
        && super::itip::answered(&mut copy, &who, &answers)
    {
        super::store(state, account.id, calendar, &copy).await?;
    }
    Ok(true)
}
