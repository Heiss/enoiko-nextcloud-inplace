//! "Import contacts" from a `.vcf` file, the Contacts app's OCS call that
//! the desktop client offers in its file menu (`client_integration` in the
//! capabilities). Decision `inplace/docs/decisions/nc-contacts-import.md`.
//!
//! As the Contacts app 8.10.2 answers (read and measured): the address
//! book is looked up first (`addressBookUri`, else `contacts`; 404
//! "Address book not found"), then the file (404 "File not found", 400
//! "Not a file", 400 "Not a vCard file" unless its type is `text/vcard` or
//! its name ends in `.vcf`). Each `BEGIN:VCARD` … `END:VCARD` block is one
//! card; a card without `UID`, or whose UID the book already holds, is
//! skipped. The answer is `{"version": 0.1, "tooltip": "Imported n
//! contacts (skipped m contacts)"}`.
//!
//! Each card is written by a PUT through the layer's own CardDAV handler
//! (`super::addressbooks::handle`), so it is stored exactly as a client's
//! upload would be, with the same permission checks.

use std::sync::Arc;

use axum::{
    Router,
    body::Body,
    extract::{Path, Request, State},
    http::{Method, StatusCode, Uri},
    middleware,
    response::Response,
    routing::post,
};
use futures::StreamExt;
use serde_json::{Value, json};

use super::super::shares::ocs;
use crate::application::ports::file_ports::FileRetrievalUseCase;
use crate::application::ports::scope_ports::{Access, Condition, Op, Scope};
use crate::application::services::scope_table::{PolicyRegistry, Site};
use crate::common::di::AppState;
use crate::domain::services::authorization::Subject;
use crate::interfaces::nextcloud::basic_auth_middleware::basic_auth_middleware;

const IMPORT: &str = "/ocs/v2.php/apps/contacts/api/v1/import/{file_id}";
const IMPORT_V1: &str = "/ocs/v1.php/apps/contacts/api/v1/import/{file_id}";
/// A vCard file larger than this is not read.
const MAX_FILE: usize = 16 * 1024 * 1024;

pub fn routes(state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route(IMPORT, post(import))
        .route(IMPORT_V1, post(import))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            crate::interfaces::middleware::policy::policy_gate_layer,
        ))
        .layer(middleware::from_fn_with_state(state, basic_auth_middleware))
}

/// The contacts area, written to: a declaration names one area, and
/// writing cards is the effect. The file is read with the caller's own
/// permissions, as any read.
pub fn declare_policies(reg: &mut PolicyRegistry) {
    for path in [IMPORT, IMPORT_V1] {
        reg.declare(
            Site::Exact(Op::Rest("POST", path)),
            vec![Condition::scope(Scope::Contacts, Access::ReadWrite)],
        );
    }
}

pub fn non_spec_ops() -> Vec<Op> {
    vec![Op::Rest("POST", IMPORT), Op::Rest("POST", IMPORT_V1)]
}

/// The cards of a vCard file and their UIDs, split as the Contacts app
/// splits them: by lines, `BEGIN:VCARD` and `END:VCARD` exactly.
pub fn split(vcf: &str) -> Vec<(Option<String>, String)> {
    let mut out = Vec::new();
    let mut current: Option<(Option<String>, Vec<&str>)> = None;
    for line in vcf.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line == "BEGIN:VCARD" {
            current = Some((None, vec![line]));
            continue;
        }
        let Some((uid, lines)) = current.as_mut() else {
            continue;
        };
        lines.push(line);
        if line == "END:VCARD" {
            let (uid, lines) = current.take().unwrap_or_default();
            out.push((uid, lines.join("\r\n") + "\r\n"));
            continue;
        }
        if let Some(u) = line.strip_prefix("UID:") {
            *uid = Some(u.to_owned());
        }
    }
    out
}

/// Nextcloud's plural forms.
pub fn tooltip(imported: usize, skipped: usize) -> String {
    let n = |k: usize, one: &str, many: &str| {
        if k == 1 {
            one.replace("%n", "1")
        } else {
            many.replace("%n", &k.to_string())
        }
    };
    let done = n(imported, "Imported %n contact", "Imported %n contacts");
    if skipped == 0 {
        done
    } else {
        format!(
            "{done} {}",
            n(skipped, "(skipped %n contact)", "(skipped %n contacts)")
        )
    }
}

async fn import(
    State(state): State<Arc<AppState>>,
    uri: Uri,
    Path(file_id): Path<String>,
    req: Request,
) -> Response {
    let answer = |status: StatusCode, data: Value| ocs(&uri, status, "", data);
    let (Some(session), Some(pool)) = (super::session(&req), state.db_pool.clone()) else {
        return answer(StatusCode::UNAUTHORIZED, json!("Not logged in"));
    };
    let caller = session.user.id;
    let book_uri = uri.query().and_then(|q| {
        url::form_urlencoded::parse(q.as_bytes())
            .find(|(k, _)| k == "addressBookUri")
            .map(|(_, v)| v.into_owned())
    });
    let explicit = book_uri.is_some();
    let book_uri = book_uri.unwrap_or_else(|| "contacts".to_owned());
    let book = match super::addressbooks::book_for_import(&state, &pool, caller, &book_uri).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let Some((book, writable)) = book else {
        return answer(StatusCode::NOT_FOUND, json!("Address book not found"));
    };
    if explicit && !writable {
        return answer(
            StatusCode::FORBIDDEN,
            json!(format!(
                "Insufficient permissions to import into the address book {book_uri}"
            )),
        );
    }

    let file = match file_id.parse::<i64>() {
        Ok(nc_id) => super::systemtags::find_object(&state, &pool, caller, nc_id).await,
        Err(_) => Ok(None),
    };
    let file = match file {
        Ok(Some(super::systemtags::Object::File(id))) => id,
        Ok(Some(_)) => return answer(StatusCode::BAD_REQUEST, json!("Not a file")),
        _ => return answer(StatusCode::NOT_FOUND, json!("File not found")),
    };
    let files = &state.applications.file_retrieval_service;
    let id = file.to_string();
    let Ok(dto) = files.get_file_with_perms(&id, Subject::User(caller)).await else {
        return answer(StatusCode::NOT_FOUND, json!("File not found"));
    };
    if &*dto.mime_type != "text/vcard" && !dto.name.to_ascii_lowercase().ends_with(".vcf") {
        return answer(StatusCode::BAD_REQUEST, json!("Not a vCard file"));
    }
    let Ok(stream) = files
        .get_file_stream_with_perms(&id, Subject::User(caller))
        .await
    else {
        return answer(StatusCode::NOT_FOUND, json!("File not found"));
    };
    let mut stream = Box::into_pin(stream);
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else {
            return answer(StatusCode::INTERNAL_SERVER_ERROR, Value::Null);
        };
        bytes.extend_from_slice(&chunk);
        if bytes.len() > MAX_FILE {
            return answer(StatusCode::BAD_REQUEST, json!("Not a vCard file"));
        }
    }
    let vcf = String::from_utf8_lossy(&bytes);

    let (mut imported, mut skipped) = (0, 0);
    let uid = super::uid(&session).to_owned();
    for (card_uid, card) in split(&vcf) {
        // Nextcloud refuses a card without UID when storing it.
        let Some(card_uid) = card_uid else {
            skipped += 1;
            continue;
        };
        let exists: Result<Option<i32>, _> = sqlx::query_scalar(
            "SELECT 1 FROM carddav.contacts WHERE address_book_id = $1 AND uid = $2 LIMIT 1",
        )
        .bind(book)
        .bind(&card_uid)
        .fetch_optional(&*pool)
        .await;
        if !matches!(exists, Ok(None)) {
            skipped += 1;
            continue;
        }
        let name: String = uuid::Uuid::new_v4().simple().to_string();
        let path = format!(
            "/remote.php/dav/addressbooks/users/{}/{}/{name}.vcf",
            urlencoding::encode(&uid),
            urlencoding::encode(&book_uri)
        );
        let Ok(mut put) = Request::builder()
            .method(Method::PUT)
            .uri(path)
            .header("Content-Type", "text/vcard; charset=utf-8")
            .header("If-None-Match", "*")
            .body(Body::from(card))
        else {
            skipped += 1;
            continue;
        };
        // The caller as the Basic-auth layer established them.
        *put.extensions_mut() = req.extensions().clone();
        let r = super::addressbooks::handle(State(state.clone()), put).await;
        if r.status().is_success() {
            imported += 1;
        } else {
            skipped += 1;
        }
    }
    answer(
        StatusCode::OK,
        json!({ "version": 0.1, "tooltip": tooltip(imported, skipped) }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards_are_split_like_the_contacts_app_splits_them() {
        let v = "junk\r\nBEGIN:VCARD\r\nVERSION:3.0\r\nUID:a-1\r\nFN:A\r\nEND:VCARD\r\n\
                 BEGIN:VCARD\nVERSION:4.0\nFN:B\nEND:VCARD\n";
        let cards = split(v);
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].0.as_deref(), Some("a-1"));
        assert!(cards[0].1.starts_with("BEGIN:VCARD\r\nVERSION:3.0"));
        assert!(cards[0].1.ends_with("END:VCARD\r\n"));
        assert_eq!(cards[1].0, None);
        assert!(split("hello\n").is_empty());
    }

    #[test]
    fn tooltips_read_like_nextclouds() {
        assert_eq!(tooltip(1, 0), "Imported 1 contact");
        assert_eq!(tooltip(0, 0), "Imported 0 contacts");
        assert_eq!(tooltip(1, 1), "Imported 1 contact (skipped 1 contact)");
        assert_eq!(tooltip(0, 2), "Imported 0 contacts (skipped 2 contacts)");
    }
}
