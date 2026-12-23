//! A folder as one ZIP file: `GET` on a collection that asks for
//! `application/zip`, by header or by `?accept=zip`, optionally only some of
//! what is in it (`files`, a JSON list, or the header `X-NC-Files`).
//!
//! Nextcloud's own download button and its apps use it, on the files tree
//! and on public links alike. The tree is read through the same requests a
//! client would send, so mounted shares are in it and nothing is that the
//! account could not fetch by itself. It is packed while it is sent:
//! memory and disk do not grow with the folder.
//!
//! Decision: `inplace/docs/decisions/nc-folder-archive.md`.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use async_zip::base::write::ZipFileWriter;
use async_zip::{Compression, ZipDateTime, ZipDateTimeBuilder, ZipEntryBuilder};
use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::Response;
use chrono::{DateTime, Datelike, Timelike, Utc};
use futures::StreamExt;
use futures::io::AsyncWriteExt;
use tokio::io::{BufWriter, DuplexStream};
use tokio_util::compat::Compat;

use crate::common::di::AppState;
use crate::inplace::files::own_dav;
use crate::inplace::multistatus::map_responses;
use crate::interfaces::errors::AppError;
use crate::interfaces::nextcloud::session::SharedNcSession;

type Answer = Pin<Box<dyn Future<Output = Result<Response, StatusCode>> + Send>>;
/// Ask the tree: method, path, depth.
pub type Ask = Arc<dyn Fn(&'static str, String) -> Answer + Send + Sync>;

type Zip = ZipFileWriter<Compat<BufWriter<DuplexStream>>>;

/// What is to be packed, if the request asks for an archive at all: names
/// in the folder, or all of it when there are none.
pub fn wanted(uri: &Uri, headers: &HeaderMap) -> Option<Vec<String>> {
    let query: Vec<(String, String)> =
        url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
            .into_owned()
            .collect();
    let asked = |name: &str| {
        query
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    };
    let by_header = headers
        .get(header::ACCEPT)
        .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"application/zip"));
    let by_query = matches!(asked("accept"), Some("zip" | "application/zip"));
    if !by_header && !by_query {
        return None;
    }
    if let Some(list) = asked("files").filter(|v| !v.is_empty()) {
        return serde_json::from_str(list).ok();
    }
    Some(
        headers
            .get_all("x-nc-files")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .map(str::to_owned)
            .collect(),
    )
}

/// [`wanted`] of a request that may ask for it.
pub fn asked(req: &Request) -> Option<Vec<String>> {
    (req.method() == Method::GET)
        .then(|| wanted(req.uri(), req.headers()))
        .flatten()
}

/// `names` in a folder of the caller's own tree; `None` when it is a file.
/// Boxed: it asks the handler that calls it.
pub fn serve(
    state: &Arc<AppState>,
    session: &SharedNcSession,
    names: Vec<String>,
    subpath: &str,
) -> Pin<Box<dyn Future<Output = Result<Option<Response>, AppError>> + Send>> {
    let subpath = subpath.to_owned();
    let (state, session) = (state.clone(), session.clone());
    let ask: Ask = Arc::new(move |method, path| {
        let (state, session) = (state.clone(), session.clone());
        Box::pin(async move {
            own_dav(
                &state,
                &session,
                method,
                &path,
                &[("depth", "1".to_owned())],
                Body::empty(),
            )
            .await
            .map_err(|e| e.status_code)
        })
    });
    let refused = |s: StatusCode| AppError::new(s, "The file could not be located", "NotFound");
    Box::pin(async move { pack(ask, &subpath, names, None).await.map_err(refused) })
}

/// The archive of `folder`, or `None` when that is a file. `title` names it
/// where the path must not be shown.
pub async fn pack(
    ask: Ask,
    folder: &str,
    names: Vec<String>,
    title: Option<&str>,
) -> Result<Option<Response>, StatusCode> {
    let folder = folder.trim_matches('/').to_owned();
    let mut listing = list(&ask, &folder).await?;
    if listing.is_empty() || !listing[0].is_folder {
        return Ok(None);
    }
    let me = listing.remove(0);
    let name = title.unwrap_or(folder.rsplit('/').next().unwrap_or(""));
    let name = if name.is_empty() { "download" } else { name };

    // Last in, first out: what is to be packed next is at the end.
    let mut todo = Vec::new();
    if names.is_empty() {
        let mut top = me;
        top.path.clone_from(&folder);
        top.name = format!("{name}/");
        todo.push(top);
    } else {
        for wanted in &names {
            let found = listing.iter().position(|i| i.name == *wanted);
            let mut item = listing.remove(found.ok_or(StatusCode::NOT_FOUND)?);
            if item.is_folder {
                item.name.push('/');
            }
            todo.push(item);
        }
        todo.reverse();
    }

    let (writer, reader) = tokio::io::duplex(256 * 1024);
    let shown = folder.clone();
    tokio::spawn(async move {
        if let Err(e) = write(&ask, writer, todo).await {
            // No central directory: every client sees that it is incomplete.
            tracing::warn!(target: "oxicloud::nc", folder = %shown, "archive ended early: {e}");
        }
    });
    let body = Body::from_stream(tokio_util::io::ReaderStream::new(reader));
    let name = urlencoding::encode(name);
    Response::builder()
        .header(header::CONTENT_TYPE, "application/zip")
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename*=UTF-8''{name}.zip; filename=\"{name}.zip\""),
        )
        // Not to be collected by a proxy before it is passed on.
        .header("x-accel-buffering", "no")
        .body(body)
        .map(Some)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

/// One thing in the tree. `name` is what it is called in the archive.
#[derive(Debug, PartialEq, Eq)]
struct Item {
    path: String,
    name: String,
    is_folder: bool,
    mime: String,
    modified: Option<DateTime<Utc>>,
}

/// The folder itself, then what is in it. Nothing for a file.
async fn list(ask: &Ask, folder: &str) -> Result<Vec<Item>, StatusCode> {
    let r = ask("PROPFIND", folder.to_owned()).await?;
    if r.status() != StatusCode::MULTI_STATUS {
        return Err(if r.status().is_success() {
            StatusCode::NOT_FOUND
        } else {
            r.status()
        });
    }
    // Read response by response: a listing is far larger than what is kept.
    let found = Arc::new(Mutex::new(Vec::new()));
    let sink = found.clone();
    let r = map_responses(r, move |block| {
        let mut all = sink.lock().unwrap_or_else(|e| e.into_inner());
        all.extend(item(&String::from_utf8_lossy(&block)));
        Vec::new()
    });
    let mut rest = r.into_body().into_data_stream();
    while let Some(piece) = rest.next().await {
        piece.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    }
    let mut all = std::mem::take(&mut *found.lock().unwrap_or_else(|e| e.into_inner()));
    for i in all.iter_mut().skip(1) {
        i.path = if folder.is_empty() {
            i.name.clone()
        } else {
            format!("{folder}/{}", i.name)
        };
    }
    Ok(all)
}

fn item(block: &str) -> Option<Item> {
    let between = |open: &str, close: &str| {
        let rest = &block[block.find(open)? + open.len()..];
        Some(&rest[..rest.find(close)?])
    };
    let href = between("<d:href>", "</d:href>")?.trim_end_matches('/');
    let last = quick_xml::escape::unescape(href.rsplit('/').next()?).ok()?;
    let modified = between("<d:getlastmodified>", "</d:getlastmodified>")
        .and_then(|d| DateTime::parse_from_rfc2822(d).ok())
        .map(|d| d.to_utc());
    Some(Item {
        path: String::new(),
        name: urlencoding::decode(&last).ok()?.into_owned(),
        is_folder: block.contains("<d:collection/>"),
        mime: between("<d:getcontenttype>", "</d:getcontenttype>")
            .unwrap_or("")
            .to_owned(),
        modified,
    })
}

async fn write(ask: &Ask, sink: DuplexStream, mut todo: Vec<Item>) -> Result<(), String> {
    let text = |e: async_zip::error::ZipError| e.to_string();
    let mut zip: Zip = ZipFileWriter::with_tokio(BufWriter::with_capacity(256 * 1024, sink));
    while let Some(i) = todo.pop() {
        if !i.is_folder {
            file(ask, &mut zip, &i).await?;
            continue;
        }
        let entry = entry(&i, Compression::Stored);
        zip.write_entry_whole(entry, &[]).await.map_err(text)?;
        let below = match list(ask, &i.path).await {
            Ok(below) => below,
            // Gone since it was listed.
            Err(StatusCode::NOT_FOUND) => continue,
            Err(e) => return Err(format!("listing a folder: {e}")),
        };
        // Folders first, as Nextcloud packs them.
        let (folders, files): (Vec<Item>, Vec<Item>) =
            below.into_iter().skip(1).partition(|b| b.is_folder);
        for mut b in files.into_iter().rev().chain(folders.into_iter().rev()) {
            let slash = if b.is_folder { "/" } else { "" };
            b.name = format!("{}{}{slash}", i.name, b.name);
            todo.push(b);
        }
    }
    let mut end = zip.close().await.map_err(text)?;
    end.close().await.map_err(|e| e.to_string())
}

async fn file(ask: &Ask, zip: &mut Zip, i: &Item) -> Result<(), String> {
    let r = match ask("GET", i.path.clone()).await {
        Ok(r) => r,
        Err(StatusCode::NOT_FOUND) => return Ok(()),
        Err(e) => return Err(format!("reading a file: {e}")),
    };
    if r.status() != StatusCode::OK {
        return Err(format!("reading a file: {}", r.status()));
    }
    let entry = entry(
        i,
        crate::common::mime_detect::zip_entry_compression(&i.mime),
    );
    let mut out = zip
        .write_entry_stream(entry)
        .await
        .map_err(|e| e.to_string())?;
    let mut body = r.into_body().into_data_stream();
    while let Some(piece) = body.next().await {
        let piece: Bytes = piece.map_err(|e| e.to_string())?;
        out.write_all(&piece).await.map_err(|e| e.to_string())?;
    }
    out.close().await.map_err(|e| e.to_string())
}

fn entry(i: &Item, compression: Compression) -> ZipEntryBuilder {
    let entry = ZipEntryBuilder::new(i.name.clone().into(), compression);
    match i.modified {
        Some(m) => entry.last_modification_date(dos_time(m)),
        None => entry,
    }
}

/// The format begins in 1980.
fn dos_time(at: DateTime<Utc>) -> ZipDateTime {
    if !(1980..2108).contains(&at.year()) {
        return ZipDateTime::default();
    }
    ZipDateTimeBuilder::new()
        .year(at.year())
        .month(at.month())
        .day(at.day())
        .hour(at.hour())
        .minute(at.minute())
        .second(at.second())
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask_for(uri: &str, headers: &[(&'static str, &str)]) -> Option<Vec<String>> {
        let mut h = HeaderMap::new();
        for (k, v) in headers {
            h.append(*k, v.parse().unwrap());
        }
        wanted(&uri.parse().unwrap(), &h)
    }

    #[test]
    fn an_archive_is_only_sent_when_asked_for() {
        // Measured: a client that takes a ZIP among others gets none.
        assert_eq!(ask_for("/a", &[]), None);
        assert_eq!(
            ask_for("/a", &[("accept", "text/html,application/zip;q=0.9")]),
            None
        );
        assert_eq!(
            ask_for("/a", &[("accept", "application/zip")]),
            Some(vec![])
        );
        assert_eq!(ask_for("/a?accept=zip", &[]), Some(vec![]));
        assert_eq!(
            ask_for("/a?accept=zip&files=%5B%22b%22%5D", &[]),
            Some(vec!["b".to_owned()])
        );
        // Not a list: no archive either.
        assert_eq!(ask_for("/a?accept=zip&files=b", &[]), None);
        assert_eq!(
            ask_for("/a?accept=zip", &[("x-nc-files", "b"), ("x-nc-files", "c")]),
            Some(vec!["b".to_owned(), "c".to_owned()])
        );
    }

    #[test]
    fn a_listed_name_is_read_back() {
        let i = item(
            "<d:response><d:href>/remote.php/dav/files/ann/x/a%20&amp;%20b/</d:href>\
             <d:prop><d:resourcetype><d:collection/></d:resourcetype>\
             <d:getlastmodified>Wed, 23 Dec 2026 12:00:00 GMT</d:getlastmodified></d:prop>\
             </d:response>",
        )
        .unwrap();
        assert_eq!(i.name, "a & b");
        assert!(i.is_folder);
        assert_eq!(i.modified.unwrap().timestamp(), 1_798_027_200);
    }
}
