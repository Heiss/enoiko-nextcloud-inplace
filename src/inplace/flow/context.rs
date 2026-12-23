//! What the engine has to know about the request behind a change.
//!
//! The triggers that fill the queue run in the database and see no request.
//! While a rule asks about one, the request's address, URL and client are
//! kept beside its task, and every connection it takes from the pool gets
//! them as the setting `inplace.request`, which the triggers copy. So a
//! change is matched with its own request, however many run at once.
//!
//! Without such a rule nothing is set, and no request pays for it.

use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::extract::Request;
use axum::http::header;
use axum::middleware::Next;
use axum::response::Response;
use sqlx::{PgConnection, PgPool};
use tokio::sync::Notify;

use super::{rule, script, store};
use crate::interfaces::middleware::rate_limit::extract_client_ip;

/// Longer client names and URLs are cut.
const MAX_TEXT: usize = 2048;

static ANY_RULE: AtomicBool = AtomicBool::new(false);
static ASKS_FOR_REQUEST: AtomicBool = AtomicBool::new(false);
static WRITTEN: Notify = Notify::const_new();
static ORIGIN: OnceLock<String> = OnceLock::new();

tokio::task_local! {
    /// The setting's value; `None` for a request that only reads.
    static REQUEST: Option<Arc<str>>;
}

/// The address clients reach the server at, for the URL a rule sees.
pub fn set_origin(base_url: &str) {
    let _ = ORIGIN.set(base_url.trim_end_matches('/').to_owned());
}

/// See which rules there are.
pub(super) async fn refresh(pool: &PgPool) -> sqlx::Result<()> {
    let rules = store::all(pool).await?;
    ANY_RULE.store(!rules.is_empty(), Ordering::Relaxed);
    let asks = rules
        .iter()
        .flat_map(|r| &r.checks.0)
        .filter_map(|c| c.compile().ok())
        .any(|m| m.needs_request())
        // Only the request tells a copied file from a new one.
        || rules
            .iter()
            .any(|r| r.event_names().iter().any(|e| e == script::COPIED));
    ASKS_FOR_REQUEST.store(asks, Ordering::Relaxed);
    Ok(())
}

/// Resolves when a request that may have written something is done.
pub(super) async fn written() {
    WRITTEN.notified().await;
}

/// Seam (main.rs): around every request.
pub async fn layer(req: Request, next: Next) -> Response {
    if !ANY_RULE.load(Ordering::Relaxed) {
        return next.run(req).await;
    }
    let reads = matches!(
        req.method().as_str(),
        "GET" | "HEAD" | "OPTIONS" | "PROPFIND" | "REPORT" | "SEARCH"
    );
    if reads {
        return REQUEST.scope(None, next.run(req)).await;
    }
    let answer = if ASKS_FOR_REQUEST.load(Ordering::Relaxed) {
        let value = serde_json::to_string(&describe(&req)).unwrap_or_default();
        REQUEST.scope(Some(value.into()), next.run(req)).await
    } else {
        next.run(req).await
    };
    WRITTEN.notify_one();
    answer
}

fn describe(req: &Request) -> rule::Request {
    let agent = req
        .headers()
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    rule::Request {
        ip: extract_client_ip(req),
        // Without the query, which may carry a secret.
        url: cut(format!(
            "{}{}",
            ORIGIN.get().map_or("", String::as_str),
            req.uri().path()
        )),
        agent: cut(agent.to_owned()),
        copy_to: copy_target(req),
    }
}

fn copy_target(req: &Request) -> Option<String> {
    if req.uri().path().ends_with("/batch/files/copy") {
        return Some(String::new());
    }
    if req.method().as_str() != "COPY" {
        return None;
    }
    let to = req.headers().get("destination")?.to_str().ok()?;
    let name = to.trim_end_matches('/').rsplit('/').next()?;
    Some(cut(urlencoding::decode(name).ok()?.into_owned()))
}

fn cut(mut text: String) -> String {
    text.truncate(text.floor_char_boundary(MAX_TEXT));
    text
}

/// Seam (db.rs): a connection of the request pool was handed out. A
/// connection keeps its last setting, so work without a request clears it;
/// a request that only reads leaves it alone, because it fires no trigger.
pub async fn mark(conn: &mut PgConnection) -> sqlx::Result<()> {
    if !ASKS_FOR_REQUEST.load(Ordering::Relaxed) {
        return Ok(());
    }
    let value = match REQUEST.try_with(Clone::clone) {
        Ok(Some(value)) => value,
        Ok(None) => return Ok(()),
        Err(_) => "".into(),
    };
    sqlx::query("SELECT set_config('inplace.request', $1, false)")
        .bind(&*value)
        .execute(conn)
        .await
        .map(|_| ())
}
