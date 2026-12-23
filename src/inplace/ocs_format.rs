//! The OCS API in XML, which is what Nextcloud answers unless JSON is asked
//! for, and its answer for an address nobody serves.
//!
//! The apps ask for JSON; scripts with `curl` and older libraries read the
//! XML. Every handler, upstream's and the layer's, answers JSON, and this
//! turns it into XML on the way out.
//!
//! Decision: `inplace/docs/decisions/nc-ocs-xml.md`.

use std::fmt::Write;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use super::dav::xml::escape;

const INVALID: &str = "Invalid query, please check the syntax. API specifications are here: \
     http://www.freedesktop.org/wiki/Specifications/open-collaboration-services.\n";

/// Seam (nextcloud/routes.rs): around every route of the Nextcloud surface.
pub async fn layer(req: Request, next: Next) -> Response {
    if !req.uri().path().starts_with("/ocs/") {
        return next.run(req).await;
    }
    let v1 = req.uri().path().starts_with("/ocs/v1.php");
    let as_json = wants_json(req.uri(), req.headers());
    let tried = req.headers().contains_key(header::AUTHORIZATION);
    let r = next.run(req).await;
    let kind = r.headers().get(header::CONTENT_TYPE);
    if r.status() == StatusCode::NOT_FOUND && kind.is_none() {
        return unknown(v1, as_json);
    }
    if r.status() == StatusCode::UNAUTHORIZED
        && !kind.is_some_and(|t| t.as_bytes().starts_with(b"application/json"))
    {
        return signed_out(v1, as_json, tried);
    }
    if !kind.is_some_and(|t| t.as_bytes().starts_with(b"application/json")) {
        return r;
    }
    let (mut parts, body) = r.into_parts();
    if as_json {
        parts.headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
        return Response::from_parts(parts, body);
    }
    let bytes = match axum::body::to_bytes(body, usize::MAX).await {
        Ok(bytes) => bytes,
        Err(e) => {
            tracing::error!(target: "oxicloud::nc", "OCS answer: {e}");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let xml = match serde_json::from_slice::<Value>(&bytes) {
        Ok(answer) if answer.get("ocs").is_some() => to_xml(&answer["ocs"], v1),
        // Not an OCS answer.
        _ => return Response::from_parts(parts, Body::from(bytes)),
    };
    parts.headers.remove(header::CONTENT_LENGTH);
    parts.headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/xml; charset=utf-8"),
    );
    Response::from_parts(parts, Body::from(xml))
}

/// `format` decides; without one the types the client accepts, of which
/// Nextcloud knows two, both only without parameters, and prefers XML.
fn wants_json(uri: &Uri, headers: &HeaderMap) -> bool {
    let query = uri.query().unwrap_or("");
    if let Some((_, format)) =
        url::form_urlencoded::parse(query.as_bytes()).find(|(k, _)| k == "format")
    {
        return format == "json";
    }
    let accepts = |wanted: &str| {
        headers
            .get_all(header::ACCEPT)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .any(|t| t.trim().eq_ignore_ascii_case(wanted))
    };
    accepts("application/json") && !accepts("application/xml")
}

/// Nobody is signed in, or not with these credentials. Only the latter gets
/// a challenge, and v1, which otherwise says 200 to everything, says 401.
fn signed_out(v1: bool, as_json: bool, tried: bool) -> Response {
    let message = if tried {
        "Unauthorised"
    } else {
        "Current user is not logged in"
    };
    let mut meta = json!({ "status": "failure", "statuscode": 997, "message": message });
    if v1 {
        meta["totalitems"] = json!("");
        meta["itemsperpage"] = json!("");
    }
    let ocs = json!({ "meta": meta, "data": [] });
    let mut r = if as_json {
        let kind = [(header::CONTENT_TYPE, "application/json; charset=utf-8")];
        (kind, json!({ "ocs": ocs }).to_string()).into_response()
    } else {
        let kind = [(header::CONTENT_TYPE, "application/xml; charset=utf-8")];
        (kind, to_xml(&ocs, v1)).into_response()
    };
    *r.status_mut() = StatusCode::UNAUTHORIZED;
    if tried {
        r.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Basic realm=\"Authorisation Required\""),
        );
    }
    r
}

fn unknown(v1: bool, as_json: bool) -> Response {
    let ocs = json!({
        "meta": { "status": "failure", "statuscode": 998, "message": INVALID },
        "data": [],
    });
    let status = if v1 {
        StatusCode::OK
    } else {
        StatusCode::NOT_FOUND
    };
    if as_json {
        return (status, axum::Json(json!({ "ocs": ocs }))).into_response();
    }
    let kind = [(header::CONTENT_TYPE, "text/xml; charset=UTF-8")];
    (status, kind, to_xml(&ocs, v1)).into_response()
}

fn to_xml(ocs: &Value, v1: bool) -> String {
    let mut out = String::from("<?xml version=\"1.0\"?>\n<ocs>\n <meta>\n");
    for name in ["status", "statuscode", "message"] {
        element(&mut out, 2, name, &ocs["meta"][name]);
    }
    if v1 {
        for name in ["totalitems", "itemsperpage"] {
            element(&mut out, 2, name, &ocs["meta"][name]);
        }
    }
    out.push_str(" </meta>\n");
    element(&mut out, 1, "data", &ocs["data"]);
    out.push_str("</ocs>\n");
    out
}

/// As PHP writes them: true is `1`, false and null are empty.
fn element(out: &mut String, depth: usize, name: &str, value: &Value) {
    let _ = write!(out, "{:depth$}<{name}", "");
    let text = match value {
        Value::Null | Value::Bool(false) => String::new(),
        Value::Bool(true) => "1".to_owned(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(items) if items.is_empty() => return out.push_str("/>\n"),
        Value::Object(items) if items.is_empty() => return out.push_str("/>\n"),
        Value::Array(items) => {
            out.push_str(">\n");
            for item in items {
                element(out, depth + 1, "element", item);
            }
            let _ = writeln!(out, "{:depth$}</{name}>", "");
            return;
        }
        Value::Object(items) => {
            out.push_str(">\n");
            for (key, item) in items {
                let key = if is_name(key) { key } else { "element" };
                element(out, depth + 1, key, item);
            }
            let _ = writeln!(out, "{:depth$}</{name}>", "");
            return;
        }
    };
    let text = super::rich_workspace::xml_text(text.as_bytes());
    let _ = writeln!(out, ">{}</{name}>", escape(&text));
}

/// Whether an element can have this name. Numbers cannot.
fn is_name(key: &str) -> bool {
    key.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_only_for_those_who_ask() {
        let json = |uri: &str, accept: Option<&'static str>| {
            let mut h = HeaderMap::new();
            if let Some(a) = accept {
                h.insert(header::ACCEPT, HeaderValue::from_static(a));
            }
            wants_json(&uri.parse().unwrap(), &h)
        };
        // Each as the reference answered.
        assert!(json("/x?format=json", None));
        assert!(json("/x", Some("application/json, text/plain, */*")));
        assert!(json("/x", Some("text/html, Application/JSON")));
        assert!(!json("/x", None));
        assert!(!json("/x", Some("*/*")));
        assert!(!json("/x?format=JSON", Some("application/json")));
        assert!(!json("/x?format=xml", Some("application/json")));
        assert!(!json("/x", Some("application/json;q=0.9")));
        assert!(!json("/x", Some("application/xml, application/json")));
    }

    #[test]
    fn values_are_written_as_php_does() {
        let ocs = json!({
            "meta": { "status": "ok", "statuscode": 100, "message": "OK" },
            "data": { "a": true, "b": false, "c": null, "d": [], "e": {}, "f": "<&\u{1}>",
                      "g": [1, "x"], "h": { "7": { "i": 1 } } },
        });
        assert_eq!(
            to_xml(&ocs, true),
            "<?xml version=\"1.0\"?>\n<ocs>\n <meta>\n  <status>ok</status>\n  \
             <statuscode>100</statuscode>\n  <message>OK</message>\n  <totalitems></totalitems>\n  \
             <itemsperpage></itemsperpage>\n </meta>\n <data>\n  <a>1</a>\n  <b></b>\n  <c></c>\n  \
             <d/>\n  <e/>\n  <f>&lt;&amp;&gt;</f>\n  <g>\n   <element>1</element>\n   \
             <element>x</element>\n  </g>\n  <h>\n   <element>\n    <i>1</i>\n   </element>\n  </h>\n \
             </data>\n</ocs>\n"
        );
    }
}
