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

use serde_json::{Value, json};

/// The Notes API version the layer implements: 1.3 (custom suffixes).
/// Chunked listing (1.2) is answered whole, which the API's compatibility
/// rules allow; attachments (1.4) are not implemented.
pub const NOTES_API_VERSION: &str = "1.3";
/// The Notes app version reported. Clients gate a few features on it; this
/// is the oldest app release with API 1.3.
const NOTES_APP_VERSION: &str = "4.5.0";

pub fn extend(payload: &mut Value) {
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
    if let Some(files) = caps.get_mut("files").and_then(Value::as_object_mut) {
        super::file_locks::extend_files_capability(files);
    }
}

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
        "resharing": false,
        "group_sharing": false,
        "public": {
            "enabled": true,
            "multiple_links": true,
            "password": { "enforced": false, "askForOptionalPassword": false },
            "expire_date": off(),
            "expire_date_internal": off(),
            "expire_date_remote": off(),
            "send_mail": false,
            "upload": false,
            "upload_files_drop": false,
            "custom_tokens": false,
        },
        "user": { "send_mail": false, "expire_date": off() },
        "group": { "enabled": false, "expire_date": off() },
        "federation": {
            "outgoing": false,
            "incoming": false,
            "expire_date": off(),
            "expire_date_supported": off(),
        },
        "sharee": {
            "query_lookup_default": false,
            "always_show_unique": true,
            "minSearchStringLength": 0,
        },
        // Shares by mail (src/inplace/share_mail.rs). Links take no
        // uploads here, so neither do they.
        "sharebymail": {
            "enabled": true,
            "send_password_by_mail": true,
            "upload_files_drop": off(),
            "password": { "enabled": true, "enforced": false },
            "expire_date": { "enabled": true, "enforced": false },
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extends_the_capabilities_tree() {
        let mut p = json!({ "ocs": { "data": { "capabilities": {
            "files_sharing": { "api_enabled": false }
        } } } });
        extend(&mut p);
        let caps = &p["ocs"]["data"]["capabilities"];
        assert_eq!(caps["files_sharing"]["api_enabled"], true);
        assert_eq!(caps["notes"]["api_version"][0], NOTES_API_VERSION);
        // The activity stream answers (decision nc-activity.md), so the
        // desktop client shows its activity tab.
        assert_eq!(caps["activity"]["apiv2"][0], "filters");
    }
}
