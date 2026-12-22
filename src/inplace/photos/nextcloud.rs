//! The catalogue in Nextcloud's unified search, which the web page and the
//! mobile apps ask: one more provider beside "Files" (two seams in
//! `ocs_handler.rs`).

use std::sync::Arc;

use axum::Json;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use uuid::Uuid;

use super::search::Hit;
use crate::common::config::server_base_path;
use crate::common::di::AppState;
use crate::interfaces::nextcloud::webdav_handler::{nc_id_of, strip_drive_root_segment};

pub const PROVIDER: &str = "photos";
const MOST: usize = 100;

fn title(state: &AppState) -> &'static str {
    if state.core.config.i18n.default_locale.starts_with("de") {
        "Fotos"
    } else {
        "Photos"
    }
}

/// Add the provider to the list of all, while the catalogue runs.
pub fn add_provider(state: &AppState, providers: &mut Value) {
    if super::catalogue().is_some()
        && let Some(list) = providers["ocs"]["data"].as_array_mut()
    {
        list.push(json!({
            "id": PROVIDER,
            "appId": "photos",
            "name": title(state),
            "icon": "/apps/photos/img/app.svg",
            "order": 6,
            "isExternalProvider": false,
            "triggers": [PROVIDER],
            "filters": { "term": "string" },
            "inAppSearch": false
        }));
    }
}

/// `GET /ocs/v2.php/search/providers/photos/search`
pub async fn respond(
    state: &Arc<AppState>,
    caller: Uuid,
    term: Option<&str>,
    limit: Option<usize>,
) -> Response {
    let hits = match super::catalogue() {
        Some(catalogue) => {
            catalogue
                .find(
                    caller,
                    term.unwrap_or_default(),
                    limit.unwrap_or(25).min(MOST),
                )
                .await
        }
        None => Ok(Vec::new()),
    };
    // Upstream's rule for a provider: a failure is an empty answer.
    let hits = hits.unwrap_or_else(|e| {
        tracing::error!(target: "oxicloud::photos", "photo search: {e}");
        Vec::new()
    });
    let entries = entries(state, &hits).await;
    Json(json!({
        "ocs": {
            "meta": { "status": "ok", "statuscode": 200, "message": "OK" },
            "data": {
                "name": title(state),
                "isPaginated": false,
                "entries": entries,
                "cursor": null
            }
        }
    }))
    .into_response()
}

async fn entries(state: &AppState, hits: &[Hit]) -> Vec<Value> {
    let uuids: Vec<String> = hits.iter().map(|h| h.file_id.to_string()).collect();
    let refs: Vec<&str> = uuids.iter().map(String::as_str).collect();
    let ids = match &state.nextcloud {
        Some(nc) => nc
            .file_ids
            .get_or_create_file_ids(&refs)
            .await
            .unwrap_or_default(),
        None => Default::default(),
    };
    hits.iter()
        .zip(&uuids)
        .filter_map(|(hit, uuid)| Some(entry(hit, nc_id_of(&ids, uuid)?)))
        .collect()
}

/// As Nextcloud's own file search answers; the apps open the file by its
/// `attributes`.
fn entry(hit: &Hit, id: i64) -> Value {
    let folder = hit
        .folder_path
        .as_deref()
        .map(|p| strip_drive_root_segment(p).trim_matches('/').to_owned())
        .unwrap_or_default();
    let path = if folder.is_empty() {
        format!("/{}", hit.name)
    } else {
        format!("/{folder}/{}", hit.name)
    };
    json!({
        "thumbnailUrl": format!("{}/index.php/core/preview?x=32&y=32&fileId={id}", server_base_path()),
        "title": hit.name,
        "subline": if folder.is_empty() { String::new() } else { format!("in {folder}") },
        "resourceUrl": format!("/f/{id}"),
        "icon": "",
        "rounded": false,
        "attributes": { "fileId": id.to_string(), "path": path }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_names_the_file_as_the_apps_expect() {
        let mut hit = Hit {
            file_id: Uuid::nil(),
            name: "a.jpg".into(),
            folder_path: Some("Personal/Urlaub/Meer".into()),
        };
        let e = entry(&hit, 12);
        assert_eq!(e["attributes"]["path"], "/Urlaub/Meer/a.jpg");
        assert_eq!(e["attributes"]["fileId"], "12");
        assert_eq!(e["subline"], "in Urlaub/Meer");
        hit.folder_path = Some("Personal".into());
        assert_eq!(entry(&hit, 12)["attributes"]["path"], "/a.jpg");
    }
}
