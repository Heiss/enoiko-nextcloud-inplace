//! Nextcloud's dashboard API: the widgets the layer can fill, their items,
//! and an account's layout and statuses.
//!
//! The Android app's home-screen widget and the desktop client read
//! `apps/dashboard/api/v1/widgets` and `…/v{1,2}/widget-items`; the web
//! dashboard keeps its layout under `…/v3/layout` and `…/v3/statuses`.
//! Decision: `inplace/docs/decisions/nc-dashboard.md`.
//!
//! Widgets served, with Nextcloud's ids, titles, orders and buttons:
//! `activity` (activities by others, from the layer's activity stream),
//! `calendar` (upcoming events, `super::upcoming`), `notes` (v1 only,
//! `super::notes::top`),
//! `files-favorites` (v2 only, as on Nextcloud) and `user_status` (others'
//! recently chosen statuses). A widget the layer does not have is not
//! listed, so the apps do not offer it.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode, Uri},
    middleware,
    response::Response,
    routing::get,
};
use chrono::Utc;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::language::{self, Language};
use super::shares::{ocs, ocs_error, params};
use crate::application::dtos::favorites_dto::ItemKind;
use crate::application::ports::favorites_ports::FavoritesUseCase;
use crate::application::ports::scope_ports::{Access, Condition, Op, Scope};
use crate::application::services::scope_table::{PolicyRegistry, Site};
use crate::common::di::AppState;
use crate::interfaces::middleware::auth::AuthUser;
use crate::interfaces::nextcloud::basic_auth_middleware::basic_auth_middleware;
use crate::interfaces::nextcloud::session::SharedNcSession;

const PREFIXES: [&str; 2] = ["/ocs/v1.php", "/ocs/v2.php"];
const WIDGETS: &str = "/apps/dashboard/api/v1/widgets";
const ITEMS_V1: &str = "/apps/dashboard/api/v1/widget-items";
const ITEMS_V2: &str = "/apps/dashboard/api/v2/widget-items";
const LAYOUT: &str = "/apps/dashboard/api/v3/layout";
const STATUSES: &str = "/apps/dashboard/api/v3/statuses";

const ACTIVITY: &str = "activity";
const CALENDAR: &str = "calendar";
const FAVORITES: &str = "files-favorites";
const NOTES: &str = "notes";
const RECOMMENDATIONS: &str = "recommendations";
const USER_STATUS: &str = "user_status";

/// Nextcloud's default layout when an account has none.
const DEFAULT_LAYOUT: [&str; 4] = [RECOMMENDATIONS, "spreed", "mail", "calendar"];
const DEFAULT_LIMIT: i64 = 7;
const MAX_LIMIT: i64 = 30;

fn paths() -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    for prefix in PREFIXES {
        out.push(("GET", format!("{prefix}{WIDGETS}")));
        out.push(("GET", format!("{prefix}{ITEMS_V1}")));
        out.push(("GET", format!("{prefix}{ITEMS_V2}")));
        out.push(("GET", format!("{prefix}{LAYOUT}")));
        out.push(("POST", format!("{prefix}{LAYOUT}")));
        out.push(("GET", format!("{prefix}{STATUSES}")));
        out.push(("POST", format!("{prefix}{STATUSES}")));
    }
    out
}

/// The paths live for the process, as the policy registry keeps them.
fn leaked() -> &'static [(&'static str, &'static str)] {
    static PATHS: std::sync::OnceLock<Vec<(&'static str, &'static str)>> =
        std::sync::OnceLock::new();
    PATHS.get_or_init(|| {
        paths()
            .into_iter()
            .map(|(m, p)| (m, &*Box::leak(p.into_boxed_str())))
            .collect()
    })
}

pub fn routes(state: Arc<AppState>) -> Router<Arc<AppState>> {
    let mut r = Router::new();
    for prefix in PREFIXES {
        r = r
            .route(&format!("{prefix}{WIDGETS}"), get(widgets))
            .route(&format!("{prefix}{ITEMS_V1}"), get(items_v1))
            .route(&format!("{prefix}{ITEMS_V2}"), get(items_v2))
            .route(&format!("{prefix}{LAYOUT}"), get(layout).post(set_layout))
            .route(
                &format!("{prefix}{STATUSES}"),
                get(statuses).post(set_statuses),
            );
    }
    r.route_layer(middleware::from_fn_with_state(
        state.clone(),
        crate::interfaces::middleware::policy::policy_gate_layer,
    ))
    .layer(middleware::from_fn_with_state(state, basic_auth_middleware))
}

/// The items show file names and activities, so they need what reading
/// the activity stream needs; the widget list and the layout are the
/// account's own settings.
pub fn declare_policies(reg: &mut PolicyRegistry) {
    for (method, path) in leaked() {
        let condition = if path.ends_with("widget-items") {
            Condition::scope(Scope::Files, Access::ReadOnly)
        } else {
            Condition::scopeless()
        };
        reg.declare(Site::Exact(Op::Rest(method, path)), vec![condition]);
    }
}

pub fn non_spec_ops() -> Vec<Op> {
    leaked().iter().map(|(m, p)| Op::Rest(m, p)).collect()
}

fn widget_list(base: &str, notes: usize, language: &str) -> Value {
    let say = |english: &'static str| language::phrase(language, english);
    let mut note_buttons = vec![json!({ "type": "new", "text": say("Create new note"),
                                        "link": format!("{base}/apps/notes/new") })];
    // Nextcloud adds "More notes" when there are more than a widget shows.
    if notes > DEFAULT_LIMIT as usize {
        note_buttons.push(json!({ "type": "more", "text": say("More notes"),
                                  "link": format!("{base}/apps/notes/") }));
    }
    json!({
        ACTIVITY: {
            "id": ACTIVITY,
            "title": say("Recent activity"),
            "order": 20,
            "icon_class": "icon-activity",
            "icon_url": format!("{base}/apps/activity/img/activity-dark.svg"),
            "widget_url": format!("{base}/apps/activity/"),
            "item_icons_round": true,
            "item_api_versions": [1, 2],
            "reload_interval": 30,
            "buttons": [{ "type": "more", "text": say("More activities"),
                          "link": format!("{base}/apps/activity/") }],
        },
        CALENDAR: {
            "id": CALENDAR,
            "title": say("Upcoming events"),
            "order": 2,
            "icon_class": "app-icon-calendar",
            "icon_url": format!("{base}/apps/calendar/img/calendar-dark.svg"),
            "widget_url": null,
            "item_icons_round": true,
            "item_api_versions": [1, 2],
            "reload_interval": 600,
            "buttons": [{ "type": "more", "text": say("More events"),
                          "link": format!("{base}/apps/calendar/") }],
        },
        FAVORITES: {
            "id": FAVORITES,
            "title": say("Favorite files"),
            "order": 0,
            "icon_class": "icon-starred-dark",
            "icon_url": format!("{base}/core/img/actions/star-dark.svg"),
            "widget_url": format!("{base}/apps/files/favorites"),
            "item_icons_round": false,
            "item_api_versions": [2],
            "reload_interval": 0,
            "buttons": [{ "type": "more", "text": say("More favorites"),
                          "link": format!("{base}/apps/files/favorites") }],
        },
        NOTES: {
            "id": NOTES,
            "title": say("Notes"),
            "order": 30,
            "icon_class": "icon-notes",
            "icon_url": format!("{base}/apps/notes/img/notes-dark.svg"),
            "widget_url": format!("{base}/apps/notes/"),
            "item_icons_round": false,
            "item_api_versions": [1],
            "reload_interval": 0,
            "buttons": note_buttons,
        },
        RECOMMENDATIONS: {
            "id": RECOMMENDATIONS,
            "title": say("Recommended files"),
            "order": 0,
            "icon_class": "icon-files-dark",
            "icon_url": format!("{base}/apps/files/img/app-dark.svg"),
            "widget_url": null,
            "item_icons_round": false,
            "item_api_versions": [1],
            "reload_interval": 0,
        },
        USER_STATUS: {
            "id": USER_STATUS,
            "title": say("Recent statuses"),
            "order": 5,
            "icon_class": "icon-user-status-dark",
            "icon_url": format!("{base}/apps/user_status/img/app-dark.svg"),
            "widget_url": null,
            "item_icons_round": true,
            "item_api_versions": [1, 2],
            "reload_interval": 0,
        },
    })
}

async fn widgets(
    State(state): State<Arc<AppState>>,
    Language(language): Language,
    session: SharedNcSession,
    uri: Uri,
) -> Response {
    let base = base(&state);
    let notes = super::notes::count(state.clone(), session).await;
    ocs(
        &uri,
        StatusCode::OK,
        "OK",
        widget_list(&base, notes, language),
    )
}

fn base(state: &AppState) -> String {
    state
        .core
        .config
        .base_url()
        .trim_end_matches('/')
        .to_owned()
}

// ───────────────────────────── items ───────────────────────────────────

/// `widgets[]`, `sinceIds[<widget>]` and `limit` as PHP reads a query.
struct ItemsQuery {
    widgets: Vec<String>,
    since: HashMap<String, String>,
    limit: i64,
}

fn items_query(uri: &Uri) -> ItemsQuery {
    let mut q = ItemsQuery {
        widgets: Vec::new(),
        since: HashMap::new(),
        limit: DEFAULT_LIMIT,
    };
    for (k, v) in url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()) {
        if k == "widgets[]" || (k.starts_with("widgets[") && k.ends_with(']')) {
            q.widgets.push(v.into_owned());
        } else if let Some(id) = k
            .strip_prefix("sinceIds[")
            .and_then(|r| r.strip_suffix(']'))
        {
            q.since.insert(id.to_owned(), v.into_owned());
        } else if k == "limit" {
            q.limit = v.parse().unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
        }
    }
    q
}

/// Nextcloud's `WidgetItem`.
fn item(title: &str, subtitle: &str, link: &str, icon: &str, since: &str, overlay: &str) -> Value {
    json!({
        "subtitle": subtitle,
        "title": title,
        "link": link,
        "iconUrl": icon,
        "overlayIconUrl": overlay,
        "sinceId": since,
    })
}

/// Which widgets to fill: those asked for, else the account's layout.
async fn shown(state: &AppState, user: Uuid, asked: Vec<String>) -> Vec<String> {
    if !asked.is_empty() {
        let mut once = HashSet::new();
        return asked
            .into_iter()
            .filter(|id| once.insert(id.clone()))
            .collect();
    }
    load(state, user).await.0
}

/// Whom the widgets are filled for.
struct Reader {
    user: AuthUser,
    language: Language,
    session: SharedNcSession,
}

/// One widget's items, as `(items, empty message)`, or `None` when the
/// widget does not answer this version.
async fn fill(
    state: &Arc<AppState>,
    Reader {
        user,
        language,
        session,
    }: &Reader,
    id: &str,
    since: Option<&str>,
    limit: i64,
    v2: bool,
) -> Option<(Vec<Value>, &'static str)> {
    let base = base(state);
    let now = Utc::now().timestamp();
    match id {
        ACTIVITY => {
            let since = since.and_then(|s| s.parse().ok()).unwrap_or(0);
            let rows =
                super::activity::recent(state, user.id, &user.username, *language, since, limit)
                    .await;
            let items = rows
                .iter()
                .map(|a| {
                    let at = a["datetime"]
                        .as_str()
                        .and_then(|d| chrono::DateTime::parse_from_rfc3339(d).ok())
                        .map_or(now, |d| d.timestamp());
                    let title = a["subject"].as_str().unwrap_or("");
                    let link = a["link"].as_str().unwrap_or("");
                    let icon = a["icon"].as_str().unwrap_or("");
                    let since = a["activity_id"].to_string();
                    let span = time_span(at, now, language.0);
                    if v2 {
                        let avatar = match a["user"].as_str() {
                            Some(uid) if !uid.is_empty() => avatar(&base, uid, 512),
                            _ => String::new(),
                        };
                        item(title, &span, link, &avatar, &since, icon)
                    } else {
                        item(title, &span, link, icon, &since, "")
                    }
                })
                .collect();
            Some((items, "No activities"))
        }
        CALENDAR => Some((
            super::upcoming::items(state, user.id, &base, language.0, now, limit as usize).await,
            "No upcoming events",
        )),
        NOTES if !v2 => {
            let top = super::notes::top(state.clone(), session.clone(), limit as usize)
                .await
                .unwrap_or_default();
            let items = top
                .into_iter()
                .map(|(n, excerpt)| {
                    let icon = if n.favorite {
                        format!("{base}/core/img/actions/starred.svg")
                    } else {
                        format!("{base}/apps/notes/img/notes-dark.svg")
                    };
                    let link = format!("{base}/apps/notes/note/{}", n.id);
                    item(
                        &n.title,
                        &excerpt,
                        &link,
                        &icon,
                        &n.modified.to_string(),
                        "",
                    )
                })
                .collect();
            Some((items, "No notes"))
        }
        FAVORITES if v2 => Some((
            favorites(state, user.id, &base, limit).await,
            "No favorites",
        )),
        RECOMMENDATIONS if !v2 => {
            let files = super::recommendations::recommended(state, session)
                .await
                .unwrap_or_default();
            let since: i64 = since.and_then(|s| s.parse().ok()).unwrap_or(0);
            let items = files
                .into_iter()
                .filter(|f| f.at > since)
                .take(limit as usize)
                .map(|f| {
                    let number = f.number;
                    let icon = if super::previews::has(&f.mime, &f.name, f.size) {
                        format!("{base}/index.php/core/preview?fileId={number}&x=256&y=256")
                    } else {
                        super::previews::icons::address(&base, &f.mime)
                    };
                    let link = format!("{base}/f/{number}");
                    item(&f.name, "", &link, &icon, &f.at.to_string(), "")
                })
                .collect();
            Some((items, ""))
        }
        USER_STATUS => {
            let pool = state.db_pool.as_deref()?;
            let since = since.and_then(|s| s.parse().ok());
            let recent = super::user_status::recent(pool, user, language.0, since, limit)
                .await
                .unwrap_or_default();
            let mut items = Vec::with_capacity(recent.len());
            for r in recent {
                let name = super::nc_profile::display_name(Some(pool), r.user_id, &r.uid).await;
                let icon = r.icon.unwrap_or_default();
                let sep = if icon.is_empty() { "" } else { " " };
                let subtitle = format!(
                    "{icon}{sep}{}, {}",
                    r.message.unwrap_or_default(),
                    time_span(r.at, now, language.0)
                );
                let link = format!("{base}/u/{}", urlencoding::encode(&r.uid));
                items.push(item(
                    &name,
                    &subtitle,
                    &link,
                    &avatar(&base, &r.uid, 44),
                    &r.at.to_string(),
                    "",
                ));
            }
            Some((items, "No recent status changes"))
        }
        _ => None,
    }
}

fn avatar(base: &str, uid: &str, size: u32) -> String {
    format!(
        "{base}/index.php/avatar/{}/{size}",
        urlencoding::encode(uid)
    )
}

/// The account's favourites: files with a preview, folders with the
/// folder icon, linked by their Nextcloud number.
async fn favorites(state: &AppState, user: Uuid, base: &str, limit: i64) -> Vec<Value> {
    let (Some(fav), Some(nc)) = (state.favorites_service.as_ref(), state.nextcloud.as_ref()) else {
        return Vec::new();
    };
    let Ok(list) = fav.get_favorites(user).await else {
        return Vec::new();
    };
    let (files, folders): (Vec<_>, Vec<_>) =
        list.iter().partition(|f| f.item_type == ItemKind::File);
    let file_ids: Vec<&str> = files.iter().map(|f| f.item_id.as_str()).collect();
    let folder_ids: Vec<&str> = folders.iter().map(|f| f.item_id.as_str()).collect();
    let mut numbers = nc
        .file_ids
        .get_or_create_file_ids(&file_ids)
        .await
        .unwrap_or_default();
    numbers.extend(
        nc.file_ids
            .get_or_create_folder_ids(&folder_ids)
            .await
            .unwrap_or_default(),
    );
    list.iter()
        .filter_map(|f| {
            let number = Uuid::parse_str(&f.item_id)
                .ok()
                .and_then(|u| numbers.get(&u).copied())?;
            let name = f.item_name.clone()?;
            let icon = if f.item_type == ItemKind::File {
                format!("{base}/index.php/core/preview?fileId={number}&x=256&y=256&mimeFallback=1")
            } else {
                format!("{base}/core/img/filetypes/folder.svg")
            };
            Some(item(
                &name,
                "",
                &format!("{base}/f/{number}"),
                &icon,
                "0",
                "",
            ))
        })
        .take(limit as usize)
        .collect()
}

async fn items_v1(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    language: Language,
    session: SharedNcSession,
    uri: Uri,
) -> Response {
    let q = items_query(&uri);
    let reader = Reader {
        user,
        language,
        session,
    };
    let mut out = serde_json::Map::new();
    for id in shown(&state, reader.user.id, q.widgets).await {
        let since = q.since.get(&id).map(String::as_str);
        if let Some((items, _)) = fill(&state, &reader, &id, since, q.limit, false).await {
            out.insert(id, Value::Array(items));
        }
    }
    ocs(&uri, StatusCode::OK, "OK", items_data(out))
}

async fn items_v2(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    language: Language,
    session: SharedNcSession,
    uri: Uri,
) -> Response {
    let q = items_query(&uri);
    let reader = Reader {
        user,
        language,
        session,
    };
    let mut out = serde_json::Map::new();
    for id in shown(&state, reader.user.id, q.widgets).await {
        let since = q.since.get(&id).map(String::as_str);
        if let Some((items, empty)) = fill(&state, &reader, &id, since, q.limit, true).await {
            let say = |english| language::phrase(language.0, english);
            let empty = if items.is_empty() { empty } else { "" };
            let half = if id == CALENDAR {
                half_empty_calendar(&items, Utc::now())
            } else {
                ""
            };
            out.insert(
                id,
                json!({ "items": items, "emptyContentMessage": say(empty),
                        "halfEmptyContentMessage": say(half) }),
            );
        }
    }
    ocs(&uri, StatusCode::OK, "OK", items_data(out))
}

/// PHP encodes an empty map as `[]`, which the reference answers.
fn items_data(out: serde_json::Map<String, Value>) -> Value {
    if out.is_empty() {
        json!([])
    } else {
        Value::Object(out)
    }
}

/// The calendar widget's "No more events today" when its first item
/// starts tomorrow or later (server time, UTC).
fn half_empty_calendar(items: &[Value], now: chrono::DateTime<Utc>) -> &'static str {
    let tomorrow = (now.date_naive() + chrono::Days::new(1))
        .and_hms_opt(0, 0, 0)
        .map_or(i64::MAX, |d| d.and_utc().timestamp());
    match items
        .first()
        .and_then(|i| i["sinceId"].as_str())
        .and_then(|s| s.parse::<i64>().ok())
    {
        Some(start) if start >= tomorrow => "No more events today",
        _ => "",
    }
}

/// PHP's `DateInterval` between two instants: whole years, months, days
/// and the seconds left over, calendar-aware.
fn interval(a: chrono::NaiveDateTime, b: chrono::NaiveDateTime) -> (u32, u32, i64, i64) {
    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
    let mut months = 0u32;
    while lo
        .checked_add_months(chrono::Months::new(months + 1))
        .is_some_and(|d| d <= hi)
    {
        months += 1;
    }
    let anchor = lo
        .checked_add_months(chrono::Months::new(months))
        .unwrap_or(lo);
    let rest = (hi - anchor).num_seconds();
    (months / 12, months % 12, rest / 86_400, rest % 86_400)
}

/// Nextcloud's `formatDateSpan`, on whole days (UTC).
fn date_span(at: chrono::NaiveDateTime, now: chrono::NaiveDateTime, language: &str) -> String {
    let (a, n) = (
        at.date().and_time(chrono::NaiveTime::MIN),
        now.date().and_time(chrono::NaiveTime::MIN),
    );
    let future = a > n;
    let (y, m, d, _) = interval(a, n);
    let pick = |f: &str, p: &str| language::phrase(language, if future { f } else { p }).to_owned();
    match (y, m, d) {
        (0, 0, 0) => language::phrase(language, "today").to_owned(),
        (0, 0, 1) => pick("tomorrow", "yesterday"),
        (0, 0, d) => plural(d, "day", future, language),
        (0, 1, _) => pick("next month", "last month"),
        (0, m, _) => plural(i64::from(m), "month", future, language),
        (1, _, _) => pick("next year", "last year"),
        (y, _, _) => plural(i64::from(y), "year", future, language),
    }
}

fn plural(n: i64, unit: &str, future: bool, language: &str) -> String {
    let many = if future {
        format!("in {{n}} {unit}s")
    } else {
        format!("{{n}} {unit}s ago")
    };
    language::counted(language, &many, n).unwrap_or_else(|| {
        let s = if n == 1 { "" } else { "s" };
        many.replace("{n}", &n.to_string())
            .replace(&format!("{unit}s"), &format!("{unit}{s}"))
    })
}

/// Nextcloud's `formatTimeSpan`: "seconds ago", "3 hours ago",
/// "yesterday", "in 7 days", …. Within a day it counts hours and
/// minutes; beyond, whole calendar days (`date_span`), as PHP does.
pub(super) fn time_span(at: i64, now: i64, language: &str) -> String {
    let to = |t: i64| {
        chrono::DateTime::from_timestamp(t, 0)
            .unwrap_or_default()
            .naive_utc()
    };
    let (a, n) = (to(at), to(now));
    let future = a > n;
    let (y, m, d, rest) = interval(a, n);
    if y > 0 || m > 0 || d > 0 {
        return date_span(a, n, language);
    }
    match (rest / 3600, rest / 60) {
        (h, _) if h > 0 => plural(h, "hour", future, language),
        (_, min) if min > 0 => plural(min, "minute", future, language),
        _ if future => language::phrase(language, "in a few seconds").to_owned(),
        _ => language::phrase(language, "seconds ago").to_owned(),
    }
}

// ───────────────────────────── layout and statuses ─────────────────────

/// A stored `(layout, statuses)` row; `NULL` is "never set".
type Stored = (Option<Vec<String>>, Option<Vec<String>>);

/// The account's layout and statuses, with Nextcloud's defaults.
async fn load(state: &AppState, user: Uuid) -> (Vec<String>, Vec<String>) {
    let row: Option<Stored> = match pool(state) {
        Some(pool) => {
            sqlx::query_as("SELECT layout, statuses FROM inplace.nc_dashboard WHERE user_id = $1")
                .bind(user)
                .fetch_optional(pool)
                .await
                .ok()
                .flatten()
        }
        None => None,
    };
    let (layout, statuses) = row.unwrap_or((None, None));
    (
        layout.unwrap_or_else(|| DEFAULT_LAYOUT.iter().map(|s| (*s).to_owned()).collect()),
        statuses.unwrap_or_default(),
    )
}

fn pool(state: &AppState) -> Option<&PgPool> {
    state.db_pool.as_deref()
}

/// A list parameter, `layout[]=a&layout[]=b`, a JSON array, or Nextcloud's
/// comma-separated string.
fn list_param(uri: &Uri, headers: &HeaderMap, body: &[u8], name: &str) -> Vec<String> {
    if let Ok(v) = serde_json::from_slice::<Value>(body)
        && let Some(a) = v.get(name).and_then(Value::as_array)
    {
        return a
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
    }
    let key = format!("{name}[]");
    let form = url::form_urlencoded::parse(body).chain(url::form_urlencoded::parse(
        uri.query().unwrap_or("").as_bytes(),
    ));
    let listed: Vec<String> = form
        .filter(|(k, _)| *k == key || (k.starts_with(&format!("{name}[")) && k.ends_with(']')))
        .map(|(_, v)| v.into_owned())
        .collect();
    if !listed.is_empty() {
        return listed;
    }
    params(uri, headers, body)
        .get(name)
        .map(|s| {
            s.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Nextcloud keeps widget ids of letters, digits, `-`, `_` and `.`, each
/// once.
pub(super) fn sanitized(list: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for id in list {
        let ok = !id.is_empty()
            && id.len() <= 64
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
        if ok && !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

async fn layout(State(state): State<Arc<AppState>>, user: AuthUser, uri: Uri) -> Response {
    let (layout, _) = load(&state, user.id).await;
    ocs(&uri, StatusCode::OK, "OK", json!({ "layout": layout }))
}

async fn statuses(State(state): State<Arc<AppState>>, user: AuthUser, uri: Uri) -> Response {
    let (_, statuses) = load(&state, user.id).await;
    ocs(&uri, StatusCode::OK, "OK", json!({ "statuses": statuses }))
}

async fn set_layout(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let layout = sanitized(list_param(&uri, &headers, &body, "layout"));
    match store(&state, user.id, "layout", &layout).await {
        Ok(()) => ocs(&uri, StatusCode::OK, "OK", json!({ "layout": layout })),
        Err(e) => failed(&uri, &e),
    }
}

async fn set_statuses(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let statuses = sanitized(list_param(&uri, &headers, &body, "statuses"));
    match store(&state, user.id, "statuses", &statuses).await {
        Ok(()) => ocs(&uri, StatusCode::OK, "OK", json!({ "statuses": statuses })),
        Err(e) => failed(&uri, &e),
    }
}

async fn store(
    state: &AppState,
    user: Uuid,
    column: &'static str,
    value: &[String],
) -> Result<(), sqlx::Error> {
    let Some(pool) = pool(state) else {
        return Err(sqlx::Error::PoolClosed);
    };
    // `column` is one of two literals above, never input.
    sqlx::query(&format!(
        "INSERT INTO inplace.nc_dashboard (user_id, {column}) VALUES ($1, $2)
         ON CONFLICT (user_id) DO UPDATE SET {column} = EXCLUDED.{column}"
    ))
    .bind(user)
    .bind(value)
    .execute(pool)
    .await?;
    Ok(())
}

fn failed(uri: &Uri, e: &dyn std::fmt::Display) -> Response {
    tracing::error!(target: "oxicloud::inplace", error = %e, "dashboard failed");
    ocs_error(uri, StatusCode::INTERNAL_SERVER_ERROR, "")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_spans_read_like_nextcloud() {
        let now = 1_000_000_000;
        assert_eq!(time_span(now - 5, now, "en"), "seconds ago");
        assert_eq!(time_span(now - 3 * 3600, now, "en"), "3 hours ago");
        assert_eq!(time_span(now - 3600, now, "en"), "1 hour ago");
        assert_eq!(time_span(now - 86_400, now, "en"), "yesterday");
        assert_eq!(time_span(now + 7 * 86_400, now, "en"), "in 7 days");
        assert_eq!(time_span(now - 400 * 86_400, now, "en"), "last year");
    }

    /// Regression: spans beyond a day counted 24-hour blocks, so an
    /// all-day event two calendar days ahead read "tomorrow" in the
    /// evening; Nextcloud counts calendar days (measured: "in 2 days").
    #[test]
    fn day_spans_count_calendar_days() {
        // 2026-12-22T21:44:46Z, as measured on the reference.
        let now = 1_797_975_886;
        assert_eq!(time_span(1_798_070_400, now, "en"), "in 2 days");
        assert_eq!(time_span(now + 2 * 3600 + 59 * 60, now, "en"), "in 2 hours");
        assert_eq!(time_span(now + 3600, now, "en"), "in 1 hour");
        assert_eq!(time_span(now + 4 * 3600, now, "en"), "in 4 hours");
        assert_eq!(time_span(now + 25 * 3600, now, "en"), "tomorrow");
        assert_eq!(time_span(now + 40 * 86_400, now, "en"), "next month");
    }

    #[test]
    fn half_empty_when_nothing_is_left_today() {
        let now = chrono::DateTime::from_timestamp(1_797_975_886, 0).unwrap();
        let tomorrow = json!([{ "sinceId": "1797986643" }]);
        let today = json!([{ "sinceId": "1797979486" }]);
        assert_eq!(
            half_empty_calendar(tomorrow.as_array().unwrap(), now),
            "No more events today"
        );
        assert_eq!(half_empty_calendar(today.as_array().unwrap(), now), "");
        assert_eq!(half_empty_calendar(&[], now), "");
    }

    // The Android widget asks `widgets[]=activity&sinceIds[activity]=212`;
    // a misread array would fill every widget or none.
    #[test]
    fn php_style_query_arrays() {
        let uri: Uri =
            "/x?widgets[]=activity&widgets[]=user_status&sinceIds[activity]=212&limit=99"
                .parse()
                .unwrap();
        let q = items_query(&uri);
        assert_eq!(q.widgets, ["activity", "user_status"]);
        assert_eq!(q.since.get("activity").map(String::as_str), Some("212"));
        assert_eq!(q.limit, MAX_LIMIT);
    }

    #[test]
    fn layout_ids_are_cleaned_and_unique() {
        let ids = sanitized(vec![
            "calendar".into(),
            "calendar".into(),
            "bad id".into(),
            "files-favorites".into(),
        ]);
        assert_eq!(ids, ["calendar", "files-favorites"]);
    }

    #[test]
    fn widget_list_names_nextclouds_widgets() {
        let w = widget_list("https://cloud.example", 0, "en");
        assert_eq!(w[FAVORITES]["item_api_versions"], json!([2]));
        assert_eq!(w[ACTIVITY]["reload_interval"], 30);
        assert_eq!(w[USER_STATUS]["title"], "Recent statuses");
        assert_eq!(w[NOTES]["buttons"].as_array().map(Vec::len), Some(1));
        let many = widget_list("https://cloud.example", 8, "en");
        assert_eq!(many[NOTES]["buttons"][1]["type"], "more");
    }
}
