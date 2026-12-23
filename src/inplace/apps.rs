//! Which apps there are, for clients that ask: the app menu
//! (`core/navigation`, the desktop client's "Apps"), the app lists of the
//! provisioning API, and the people picker (`core/autocomplete`).
//!
//! Nextcloud's features are part of the server here, so the lists name the
//! apps whose job the layer does, and none can be switched on or off this
//! way. The menu's addresses are Nextcloud's; `links` leads them to
//! Enoiko's pages. Decision: `inplace/docs/decisions/nc-apps.md`.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{StatusCode, Uri};
use axum::middleware;
use axum::response::Response;
use axum::routing::get;
use serde_json::{Value, json};

use super::language::{self, Language, Name, phrase};
use super::shares::ocs;
use crate::application::ports::scope_ports::{Access, Condition, Op, Scope};
use crate::application::services::scope_table::{PolicyRegistry, Site};
use crate::common::config::FeaturesConfig;
use crate::common::di::AppState;
use crate::domain::entities::user::UserRole;
use crate::interfaces::middleware::auth::AuthUser;
use crate::interfaces::nextcloud::basic_auth_middleware::basic_auth_middleware;
use crate::interfaces::nextcloud::session::SharedNcSession;

const MENU_V1: &str = "/ocs/v1.php/core/navigation/apps";
const MENU_V2: &str = "/ocs/v2.php/core/navigation/apps";
const SETTINGS_V1: &str = "/ocs/v1.php/core/navigation/settings";
const SETTINGS_V2: &str = "/ocs/v2.php/core/navigation/settings";
const PEOPLE_V1: &str = "/ocs/v1.php/core/autocomplete/get";
const PEOPLE_V2: &str = "/ocs/v2.php/core/autocomplete/get";

/// The menu is the same for any credential; the picker reads the roster.
const POLICIES: [(&str, bool); 6] = [
    (MENU_V1, false),
    (MENU_V2, false),
    (SETTINGS_V1, false),
    (SETTINGS_V2, false),
    (PEOPLE_V1, true),
    (PEOPLE_V2, true),
];

pub fn routes(state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route(MENU_V1, get(menu))
        .route(MENU_V2, get(menu))
        .route(SETTINGS_V1, get(settings))
        .route(SETTINGS_V2, get(settings))
        .route(PEOPLE_V1, get(super::sharees::complete))
        .route(PEOPLE_V2, get(super::sharees::complete))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            crate::interfaces::middleware::policy::policy_gate_layer,
        ))
        .layer(middleware::from_fn_with_state(state, basic_auth_middleware))
        .route("/ocs/v1.php/config", get(config))
        .route("/ocs/v2.php/config", get(config))
}

pub fn declare_policies(reg: &mut PolicyRegistry) {
    for (path, roster) in POLICIES {
        let condition = if roster {
            Condition::scope(Scope::Sharing, Access::ReadOnly)
        } else {
            Condition::scopeless()
        };
        reg.declare(Site::Exact(Op::Rest("GET", path)), vec![condition]);
    }
}

pub fn non_spec_ops() -> Vec<Op> {
    POLICIES.iter().map(|(p, _)| Op::Rest("GET", p)).collect()
}

/// What an address starts with: nothing, or the server's own address when
/// the client asks for `absolute=true`.
fn prefix(state: &AppState, uri: &Uri) -> String {
    let absolute = url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
        .any(|(k, v)| k == "absolute" && matches!(v.as_ref(), "true" | "1"));
    if absolute {
        state
            .core
            .config
            .base_url()
            .trim_end_matches('/')
            .to_owned()
    } else {
        crate::common::config::server_base_path().to_owned()
    }
}

/// `(app, order, name, icon)` as the reference's menu has them, those that
/// are switched on.
fn entries(on: &FeaturesConfig) -> Vec<(&'static str, i32, &'static str, &'static str)> {
    [
        (true, "files", -99, "Files", "app.svg"),
        (on.enable_photos, "photos", -97, "Photos", "photos.svg"),
        (
            on.enable_calendars,
            "calendar",
            -94,
            "Calendar",
            "calendar.svg",
        ),
        (on.enable_contacts, "contacts", -93, "Contacts", "app.svg"),
        (
            on.enable_recent_changes,
            "activity",
            -88,
            "Activity",
            "activity.svg",
        ),
        (true, "notes", 10, "Notes", "notes.svg"),
    ]
    .into_iter()
    .filter(|e| e.0)
    .map(|(_, app, order, name, icon)| (app, order, name, icon))
    .collect()
}

async fn menu(
    State(state): State<Arc<AppState>>,
    Language(language): Language,
    uri: Uri,
) -> Response {
    let base = prefix(&state, &uri);
    let list = entries(&state.core.config.features)
        .into_iter()
        .map(|(app, order, name, icon)| {
            json!({
                "id": app,
                "order": order,
                "href": format!("{base}/apps/{app}/"),
                "icon": format!("{base}/apps/{app}/img/{icon}"),
                "type": "link",
                "name": phrase(language, name),
                "app": app,
                "active": false,
                "unread": 0,
                "classes": "",
                "default": app == "files",
            })
        })
        .collect();
    ocs(&uri, StatusCode::OK, "", Value::Array(list))
}

/// The menu behind the picture. "Log out" is left out: Nextcloud's address
/// for it carries a token of the browser session, which a client asking here
/// has none of.
async fn settings(
    State(state): State<Arc<AppState>>,
    Language(language): Language,
    session: SharedNcSession,
    user: AuthUser,
    uri: Uri,
) -> Response {
    let base = prefix(&state, &uri);
    let admin = user.kind.role().at_least(UserRole::Admin);
    let uid = urlencoding::encode(&session.raw_username).into_owned();
    let personal = if admin {
        "Personal settings"
    } else {
        "Settings"
    };
    let list = [
        (
            true,
            "profile",
            1,
            format!("/u/{uid}"),
            phrase(language, "View profile"),
            "",
        ),
        (
            true,
            "settings_personal",
            3,
            "/settings/user".into(),
            phrase(language, personal),
            "/apps/settings/img/personal.svg",
        ),
        (
            admin,
            "settings_administration",
            4,
            "/settings/admin".into(),
            phrase(language, "Administration settings"),
            "/apps/settings/img/admin.svg",
        ),
        (
            admin,
            "core_users",
            6,
            "/settings/users".into(),
            language::name(language, Name::Accounts),
            "/apps/settings/img/users.svg",
        ),
    ]
    .into_iter()
    .filter(|e| e.0)
    .map(|(_, id, order, href, name, icon)| {
        json!({
            "type": "settings",
            "id": id,
            "order": order,
            "href": format!("{base}{href}"),
            "name": name,
            "active": false,
            "unread": 0,
            "icon": if icon.is_empty() { String::new() } else { format!("{base}{icon}") },
            "classes": "",
        })
    })
    .collect();
    ocs(&uri, StatusCode::OK, "", Value::Array(list))
}

/// `/ocs/v1.php/config`, for anyone: the OCS version spoken.
async fn config(State(state): State<Arc<AppState>>, uri: Uri) -> Response {
    let base = state.core.config.base_url();
    let host = base.split_once("://").map_or("", |(_, rest)| rest);
    let host = host.split('/').next().unwrap_or_default();
    let data = json!({
        "version": "1.7",
        "website": "Nextcloud",
        "host": host,
        "contact": "",
        "ssl": base.starts_with("https://").to_string(),
    });
    ocs(&uri, StatusCode::OK, "", data)
}

// ─────────────────── the provisioning API's app lists ───────────────────

/// The apps whose job is done here, with the names the reference has them
/// under. Those of no use to a client (updates, support, …) are not listed.
const APPS: [(&str, &str); 36] = [
    ("activity", "Activity"),
    ("calendar", "Calendar"),
    ("comments", "Comments"),
    ("contacts", "Contacts"),
    ("contactsinteraction", "Contacts Interaction"),
    ("dashboard", "Dashboard"),
    ("dav", "WebDAV"),
    ("files", "Files"),
    ("files_automatedtagging", "Files automated tagging"),
    ("files_downloadlimit", "Files download limit"),
    ("files_lock", "Temporary files lock"),
    ("files_pdfviewer", "PDF viewer"),
    ("files_reminders", "File reminders"),
    ("files_sharing", "File sharing"),
    ("files_trashbin", "Deleted files"),
    ("files_versions", "Versions"),
    ("impersonate", "Impersonate"),
    ("integration_paperless", "Paperless integration"),
    ("notes", "Notes"),
    ("notifications", "Notifications"),
    ("oauth2", "OAuth 2.0"),
    ("password_policy", "Password policy"),
    ("photos", "Photos"),
    ("profile", "Profile"),
    ("provisioning_api", "Provisioning API"),
    ("sharebymail", "Share by mail"),
    ("suspicious_login", "Suspicious Login"),
    ("systemtags", "Collaborative tags"),
    ("text", "Text"),
    ("theming", "Theming"),
    ("twofactor_backupcodes", "Two factor backup codes"),
    ("twofactor_totp", "Two-Factor TOTP Provider"),
    ("user_status", "User status"),
    ("viewer", "Viewer"),
    ("workflow_script", "Workflow external scripts"),
    ("workflowengine", "Nextcloud workflow engine"),
];

/// `GET cloud/apps`, all of them or by `filter`; and `GET cloud/user/apps`.
pub(super) async fn list(uri: Uri) -> Response {
    let filter = url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
        .find(|(k, v)| k == "filter" && !v.is_empty())
        .map(|(_, v)| v.into_owned());
    let apps: Vec<&str> = match filter.as_deref() {
        None | Some("enabled") => APPS.iter().map(|(id, _)| *id).collect(),
        Some("disabled") => Vec::new(),
        Some(_) => return super::provisioning::fail(&uri, 101, "Invalid filter"),
    };
    ocs(&uri, StatusCode::OK, "", json!({ "apps": apps }))
}

/// `GET cloud/apps/{app}`.
pub(super) async fn one(uri: Uri, Path(app): Path<String>) -> Response {
    match APPS.iter().find(|(id, _)| *id == app) {
        Some((id, name)) => ocs(
            &uri,
            StatusCode::OK,
            "",
            json!({ "id": id, "name": name, "version": env!("CARGO_PKG_VERSION") }),
        ),
        None => super::provisioning::unknown_app(&uri),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_menu_has_what_is_switched_on() {
        let mut on = FeaturesConfig::default();
        let ids =
            |on: &FeaturesConfig| -> Vec<&str> { entries(on).into_iter().map(|e| e.0).collect() };
        assert_eq!(
            ids(&on),
            [
                "files", "photos", "calendar", "contacts", "activity", "notes"
            ]
        );
        on.enable_photos = false;
        on.enable_calendars = false;
        assert_eq!(ids(&on), ["files", "contacts", "activity", "notes"]);
    }

    #[test]
    fn the_app_list_is_sorted() {
        assert!(APPS.is_sorted_by_key(|(id, _)| *id));
    }
}
