//! The layer's blocks of the OCS capabilities answer.
//!
//! Clients decide from capabilities whether a feature exists: Notes apps
//! read `notes.api_version`, and every client shows its share sheet only
//! when `files_sharing.api_enabled` is true. Upstream advertises neither,
//! because it has neither API. The layer has both (`super::notes`,
//! `super::shares`), so it advertises them here (one seam in
//! `ocs_handler::capabilities_response`), in Nextcloud 35's shape.
//!
//! Only what the layer implements is switched on. Everything else is
//! advertised as off rather than left out, because a client reads a
//! missing key as Nextcloud's default, which is often "on".

use crate::common::di::AppState;
use serde_json::{Value, json};

/// The Notes API version the layer implements: 1.3 (custom suffixes).
/// Chunked listing (1.2) is answered whole, which the API's compatibility
/// rules allow; attachments (1.4) are not implemented.
pub const NOTES_API_VERSION: &str = "1.3";
/// The Notes app version reported. Clients gate a few features on it; this
/// is the oldest app release with API 1.3.
const NOTES_APP_VERSION: &str = "4.5.0";

/// `base_url` and `min_password_length` are the instance's, for the
/// password_policy block.
pub fn extend(payload: &mut Value, base_url: &str, min_password_length: u8) {
    let Some(caps) = payload
        .pointer_mut("/ocs/data/capabilities")
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    caps.insert("notes".into(), notes());
    caps.insert("files_sharing".into(), files_sharing());
    caps.insert("activity".into(), super::activity::capability());
    caps.insert("downloadlimit".into(), super::download_limit::capability());
    caps.insert("recommendations".into(), json!({ "enabled": true }));
    caps.insert("user_status".into(), super::user_status::capability());
    caps.insert(
        "password_policy".into(),
        super::password_policy::capability(base_url, min_password_length),
    );
    caps.insert("notifications".into(), notifications());
    // System tags are served (`super::dav::systemtags`).
    caps.insert("systemtags".into(), json!({ "enabled": true }));
    // The account fields' visibility scopes `cloud/users/{userid}` answers
    // (`super::ocs_user`), as the reference advertises them.
    caps.insert(
        "provisioning_api".into(),
        json!({
            "version": "2.0.0",
            "AccountPropertyScopesVersion": 2,
            "AccountPropertyScopesFederatedEnabled": true,
            "AccountPropertyScopesPublishedEnabled": false,
        }),
    );
    // The desktop client's file menu offers these actions
    // (`super::dav::contacts_import`).
    caps.insert(
        "client_integration".into(),
        json!({ "contacts": { "version": 0.1, "context-menu": [{
            "name": "Import contacts",
            "url": "/ocs/v2.php/apps/contacts/api/v1/import/{fileId}",
            "method": "POST",
            "mimetype_filters": "text/vcard",
        }] } }),
    );
    // Nextcloud's answer when the caller is not being slowed down; the
    // clients only read it to explain a delay.
    caps.insert(
        "bruteforce".into(),
        json!({ "delay": 0, "allow-listed": false }),
    );
    if let Some(files) = caps.get_mut("files").and_then(Value::as_object_mut) {
        super::file_locks::extend_files_capability(files);
        // Chunks of one upload may arrive in parallel: five concurrent
        // chunk PUTs assemble correctly (test_client_capabilities.py), and
        // Nextcloud advertises five.
        if let Some(chunked) = files
            .get_mut("chunked_upload")
            .and_then(Value::as_object_mut)
        {
            chunked.insert("max_parallel_count".into(), 5.into());
        }
        // Versions are listed, restored, labelled and deleted
        // (`super::dav::versions`); the apps show their version tab only
        // when this says so.
        files.insert("versioning".into(), true.into());
        files.insert("version_labeling".into(), true.into());
        files.insert("version_deletion".into(), true.into());
        // `super::dav::comments`.
        files.insert("comments".into(), true.into());
        // The apps offer "edit" on text files only with this entry.
        files.insert(
            "directEditing".into(),
            super::direct_editing::capability(base_url),
        );
        // Upstream's trashbin deletes single items and empties the bin.
        files.insert("delete_from_trash".into(), true.into());
        // Names the clients refuse locally, Nextcloud's defaults. Upstream
        // refuses `/`, `\` and NUL itself (`validate_storage_name`) and
        // takes the rest, so nothing Nextcloud allows is refused here.
        files.insert("forbidden_filenames".into(), json!([".htaccess"]));
        files.insert("forbidden_filename_basenames".into(), json!([]));
        files.insert(
            "forbidden_filename_characters".into(),
            json!(["\\", "/", "\n"]),
        );
        files.insert(
            "forbidden_filename_extensions".into(),
            json!([".filepart", ".part"]),
        );
        files.insert("windows_compatible_filenames".into(), false.into());
        files.insert("blacklisted_files".into(), json!([".htaccess"]));
        // No file conversions are offered; Nextcloud lists none either
        // without a conversion provider.
        files.insert("file_conversions".into(), json!([]));
    }
    if let Some(core) = caps.get_mut("core").and_then(Value::as_object_mut) {
        // Served by `super::legacy_webdav`, as Nextcloud reports it.
        core.insert("webdav-root".into(), "remote.php/webdav".into());
        // `GET /ocs/v2.php/core/getapppassword` exists.
        core.insert("can-create-app-token".into(), true.into());
        // Accounts keep no language, locale or time zone of their own;
        // Nextcloud's answer for an account that set none.
        core.insert(
            "user".into(),
            json!({ "language": "", "locale": "", "timezone": "UTC" }),
        );
    }
    if let Some(dav) = caps.get_mut("dav").and_then(Value::as_object_mut) {
        // `POST /remote.php/dav/bulk` (`super::bulk_upload`); the desktop
        // client batches small files only when this is advertised.
        dav.insert("bulkupload".into(), "1.0".into());
        // SEARCH filters and sorts on these (`super::dav::search`); the
        // apps sort their media view by upload time only when told.
        // Creation time is not stored, so it is not advertised.
        dav.insert("search_supports_upload_time".into(), true.into());
        dav.insert("search_supports_last_activity".into(), true.into());
    }
    if let Some(theming) = caps.get_mut("theming").and_then(Value::as_object_mut) {
        // The product name the clients show; decision nc-productname.md.
        theming.insert("name".into(), PRODUCT_NAME.into());
        theming.insert("productName".into(), PRODUCT_NAME.into());
        complete_theming(theming);
    }
}

/// What the layer serves of the notifications app: the OCS endpoints in
/// `super::notifications` (one notification, dismissal, `exists`, rich
/// subjects, web actions) and push (`super::push`: device registration,
/// encrypted object data, delete pushes). The Android and iOS apps
/// register for push only when `push` names `devices`.
fn notifications() -> Value {
    json!({
        "ocs-endpoints": ["list", "get", "delete", "delete-all", "rich-strings",
                          "action-web", "exists"],
        "push": ["devices", "object-data", "delete"],
    })
}

/// Nextcloud's default primary colour.
const NC_COLOR: &str = "#00679e";
/// The colour upstream answers.
const UPSTREAM_COLOR: &str = "#0082c9";

/// The theming keys Nextcloud 35 adds beside upstream's, derived from
/// upstream's colours so the apps tint themselves with the instance's
/// colour rather than their built-in blue. Keys upstream already set are
/// kept.
fn complete_theming(theming: &mut serde_json::Map<String, Value>) {
    // Upstream's colour is a constant, not a setting: answer Nextcloud's
    // default instead, so the apps keep the colour they had.
    for k in [
        "color",
        "color-element",
        "color-element-bright",
        "color-element-dark",
        "background",
    ] {
        if theming.get(k).and_then(Value::as_str) == Some(UPSTREAM_COLOR) {
            theming.insert(k.into(), NC_COLOR.into());
        }
    }
    for k in ["logo", "logoheader"] {
        let served = theming
            .get(k)
            .and_then(Value::as_str)
            .and_then(super::theming::logo_url);
        if let Some(url) = served {
            theming.insert(k.into(), url.into());
        }
    }
    let text = |k: &str, d: &str| -> String {
        theming
            .get(k)
            .and_then(Value::as_str)
            .unwrap_or(d)
            .to_owned()
    };
    let color = text("color", NC_COLOR);
    let color_text = text("color-text", "#ffffff");
    let background = match theming.get("background").and_then(Value::as_str) {
        Some(b) if b.starts_with('#') => b.to_owned(),
        _ => color.clone(),
    };
    let cache_buster = {
        use md5::{Digest, Md5};
        let digest = Md5::digest(format!("{color}{background}{color_text}"));
        hex::encode(digest)[..8].to_owned()
    };
    let derived = [
        ("primaryColor", json!(color)),
        ("backgroundColor", json!(background)),
        ("defaultPrimaryColor", json!(color)),
        ("defaultBackgroundColor", json!(background)),
        ("background-text", json!(color_text)),
        ("inverted", json!(false)),
        ("slogan", json!("a safe home for all your data")),
        ("imprintUrl", json!("")),
        ("privacyUrl", json!("")),
        ("cacheBuster", json!(cache_buster)),
        ("enabledThemes", json!(["default"])),
        ("toastTimeout", json!(7000)),
        ("toastTimeoutValues", json!([7000, 15000, 30000, -1])),
    ];
    for (k, v) in derived {
        theming.entry(k).or_insert(v);
    }
}

/// What the clients call this server, as `status.php` does.
const PRODUCT_NAME: &str = "Nextcloud";

fn notes() -> Value {
    json!({
        "api_version": [NOTES_API_VERSION],
        "version": NOTES_APP_VERSION,
        // Per user in Nextcloud; the capabilities answer is shared, so the
        // default is reported. The settings endpoint has the user's value.
        "notes_path": "Notes",
    })
}

fn off() -> Value {
    json!({ "enabled": false })
}

fn files_sharing() -> Value {
    json!({
        "api_enabled": true,
        // Read, update, create, delete, share: Nextcloud's default for a
        // new user share.
        "default_permissions": 31,
        "exclude_reshare_from_edit": false,
        "resharing": true,
        // Shares with groups are role grants (`super::shares`).
        "group_sharing": true,
        "public": {
            "enabled": true,
            "multiple_links": true,
            "password": { "enforced": false, "askForOptionalPassword": false },
            "expire_date": off(),
            "expire_date_internal": off(),
            "expire_date_remote": off(),
            "send_mail": false,
            "upload": true,
            "upload_files_drop": true,
            "custom_tokens": false,
        },
        // User and group shares take an expiry date.
        "user": { "send_mail": false, "expire_date": { "enabled": true } },
        "group": { "enabled": true, "expire_date": { "enabled": true } },
        // Nextcloud's two switches (src/inplace/federation/mod.rs).
        "federation": {
            "outgoing": super::federation::outgoing(),
            "incoming": super::federation::incoming(),
            "expire_date": off(),
            "expire_date_supported": off(),
        },
        "sharee": {
            "query_lookup_default": false,
            "always_show_unique": true,
            "minSearchStringLength": 0,
        },
        // Shares by mail (src/inplace/share_mail.rs) are links, and take
        // uploads as those do.
        "sharebymail": {
            "enabled": true,
            "send_password_by_mail": true,
            "upload_files_drop": { "enabled": true },
            "password": { "enabled": true, "enforced": false },
            "expire_date": { "enabled": true, "enforced": false },
        },
    })
}

/// The sharing capabilities that follow the administrator's settings
/// (app config, decision `nc-app-config.md`), filled in on each answer:
/// enforced link passwords, default and enforced expiry, group sharing.
/// Seam beside `theming::themed` in `interfaces/nextcloud/ocs_handler.rs`.
pub async fn configured(state: &AppState, body: bytes::Bytes) -> bytes::Bytes {
    use super::app_config::{flag, number};
    let Ok(mut v) = serde_json::from_slice::<Value>(&body) else {
        return body;
    };
    let password = flag(state, "core", "shareapi_enforce_links_password", false).await;
    let expiry = async |default: &str, enforce: &str, days: &str, chosen: Option<&str>| {
        if !flag(state, "core", default, false).await {
            return json!({ "enabled": false });
        }
        let max = number(state, "core", days, 7).await;
        let mut e = json!({
            "enabled": true,
            "days": max,
            "enforced": flag(state, "core", enforce, false).await,
        });
        if let Some(chosen) = chosen {
            e["default_days"] = number(state, "core", chosen, max).await.min(max).into();
        }
        e
    };
    let link = expiry(
        "shareapi_default_expire_date",
        "shareapi_enforce_expire_date",
        "shareapi_expire_after_n_days",
        Some("link_defaultExpDays"),
    )
    .await;
    let internal = expiry(
        "shareapi_default_internal_expire_date",
        "shareapi_enforce_internal_expire_date",
        "shareapi_internal_expire_after_n_days",
        None,
    )
    .await;
    let groups = super::app_config::value_or(state, "core", "shareapi_allow_group_sharing", "yes")
        .await
        != "no";
    let Some(caps) = v.pointer_mut("/ocs/data/capabilities") else {
        return body;
    };
    if let Some(sharing) = caps.get_mut("files_sharing") {
        sharing["public"]["password"]["enforced"] = password.into();
        sharing["public"]["expire_date"] = link.clone();
        sharing["public"]["expire_date_internal"] = internal;
        sharing["group_sharing"] = groups.into();
        sharing["group"]["enabled"] = groups.into();
    }
    if let Some(mail) = caps.get_mut("sharebymail") {
        mail["password"]["enforced"] = password.into();
        mail["expire_date"]["enforced"] = link["enforced"].as_bool().unwrap_or(false).into();
    }
    serde_json::to_vec(&v).map_or(body, bytes::Bytes::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extends_the_capabilities_tree() {
        let mut p = json!({ "ocs": { "data": { "capabilities": {
            "files_sharing": { "api_enabled": false },
            "files": { "versioning": false },
            "core": { "webdav-root": "remote.php/dav" },
            "dav": { "chunking": "1.0" },
            "theming": { "name": "Enoiko", "color": "#123456", "background": "#123456" }
        } } } });
        extend(&mut p, "https://cloud.example", 8);
        let caps = &p["ocs"]["data"]["capabilities"];
        assert_eq!(caps["files_sharing"]["api_enabled"], true);
        assert_eq!(caps["notes"]["api_version"][0], NOTES_API_VERSION);
        // The activity stream answers (decision nc-activity.md), so the
        // desktop client shows its activity tab.
        assert_eq!(caps["activity"]["apiv2"][0], "filters");
        // Upstream said "no versions" although the layer serves them, so
        // the apps hid their version tab.
        assert_eq!(caps["files"]["versioning"], true);
        assert_eq!(caps["files"]["version_labeling"], true);
        assert_eq!(caps["files"]["comments"], true);
        assert_eq!(
            caps["files"]["forbidden_filename_characters"],
            json!(["\\", "/", "\n"])
        );
        assert_eq!(caps["core"]["webdav-root"], "remote.php/webdav");
        assert_eq!(caps["dav"]["bulkupload"], "1.0");
        // SEARCH is served (decision nc-dav-search.md); the apps read these
        // before sorting their media view by upload time.
        assert_eq!(caps["dav"]["search_supports_upload_time"], true);
        assert_eq!(caps["dav"].get("search_supports_creation_time"), None);
        assert_eq!(caps["core"]["user"]["timezone"], "UTC");
        assert_eq!(caps["theming"]["name"], "Nextcloud");
        assert_eq!(caps["systemtags"]["enabled"], true);
        assert_eq!(
            caps["client_integration"]["contacts"]["context-menu"][0]["url"],
            "/ocs/v2.php/apps/contacts/api/v1/import/{fileId}"
        );
        // Push is served (decision nc-push.md); without `devices` the
        // phone apps never registered for it.
        assert_eq!(caps["notifications"]["push"][0], "devices");
        // The apps tint themselves from primaryColor; it was missing.
        assert_eq!(caps["theming"]["primaryColor"], "#123456");
        assert_eq!(caps["theming"]["background-text"], "#ffffff");
    }
}
