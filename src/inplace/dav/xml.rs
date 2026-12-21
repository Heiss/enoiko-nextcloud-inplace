//! Multistatus rendering for the Nextcloud-shaped DAV front.
//!
//! Prefixes match what Nextcloud (sabre/dav) sends, so a byte-level diff
//! against the reference stays readable; clients only care about the
//! namespaces. A property is named by `(namespace, local name)`.

use crate::application::adapters::webdav_adapter::QualifiedName;

pub const DAV: &str = "DAV:";
pub const CALDAV: &str = "urn:ietf:params:xml:ns:caldav";
pub const CARDDAV: &str = "urn:ietf:params:xml:ns:carddav";
pub const CS: &str = "http://calendarserver.org/ns/";
pub const OC: &str = "http://owncloud.org/ns";
pub const NC: &str = "http://nextcloud.org/ns";
pub const ICAL: &str = "http://apple.com/ns/ical/";

const PREFIXES: [(&str, &str); 7] = [
    ("d", DAV),
    ("cal", CALDAV),
    ("card", CARDDAV),
    ("cs", CS),
    ("oc", OC),
    ("nc", NC),
    ("x1", ICAL),
];

fn prefix(ns: &str) -> Option<&'static str> {
    PREFIXES.iter().find(|(_, n)| *n == ns).map(|(p, _)| *p)
}

pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

/// A property value: already-rendered inner XML (trusted, built by this
/// module's callers) or text that still needs escaping.
pub enum Value {
    Empty,
    Text(String),
    Xml(String),
}

impl Value {
    pub fn href(h: &str) -> Value {
        Value::Xml(format!("<d:href>{}</d:href>", escape(h)))
    }
    pub fn hrefs<'a>(hs: impl IntoIterator<Item = &'a str>) -> Value {
        Value::Xml(
            hs.into_iter()
                .map(|h| format!("<d:href>{}</d:href>", escape(h)))
                .collect(),
        )
    }
}

/// One `<d:response>`: a href and the props found / not found on it.
pub struct Response {
    href: String,
    found: Vec<(QualifiedName, Value)>,
    missing: Vec<QualifiedName>,
}

impl Response {
    pub fn new(href: impl Into<String>) -> Self {
        Self {
            href: href.into(),
            found: Vec::new(),
            missing: Vec::new(),
        }
    }

    pub fn found(&mut self, name: &QualifiedName, value: Value) {
        self.found.push((name.clone(), value));
    }

    pub fn missing(&mut self, name: &QualifiedName) {
        self.missing.push(name.clone());
    }

    fn render(&self, out: &mut String) {
        out.push_str("<d:response><d:href>");
        out.push_str(&escape(&self.href));
        out.push_str("</d:href>");
        if !self.found.is_empty() {
            out.push_str("<d:propstat><d:prop>");
            for (name, value) in &self.found {
                element(out, name, value);
            }
            out.push_str("</d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>");
        }
        if !self.missing.is_empty() {
            out.push_str("<d:propstat><d:prop>");
            for name in &self.missing {
                element(out, name, &Value::Empty);
            }
            out.push_str("</d:prop><d:status>HTTP/1.1 404 Not Found</d:status></d:propstat>");
        }
        out.push_str("</d:response>");
    }
}

fn element(out: &mut String, name: &QualifiedName, value: &Value) {
    let (open, close) = match prefix(&name.namespace) {
        Some(p) => (format!("{p}:{}", name.name), format!("{p}:{}", name.name)),
        None => (
            format!("x:{} xmlns:x=\"{}\"", name.name, escape(&name.namespace)),
            format!("x:{}", name.name),
        ),
    };
    match value {
        Value::Empty => {
            out.push('<');
            out.push_str(&open);
            out.push_str("/>");
        }
        Value::Text(t) => {
            out.push_str(&format!("<{open}>{}</{close}>", escape(t)));
        }
        Value::Xml(x) => {
            out.push_str(&format!("<{open}>{x}</{close}>"));
        }
    }
}

pub fn multistatus(responses: &[Response]) -> String {
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<d:multistatus");
    for (p, ns) in PREFIXES {
        out.push_str(&format!(" xmlns:{p}=\"{ns}\""));
    }
    out.push('>');
    for r in responses {
        r.render(&mut out);
    }
    out.push_str("</d:multistatus>");
    out
}

pub fn qn(ns: &str, name: &str) -> QualifiedName {
    QualifiedName::new(ns, name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_found_and_missing_with_known_and_foreign_namespaces() {
        let mut r = Response::new("/remote.php/dav/");
        r.found(&qn(DAV, "current-user-principal"), Value::href("/p/a&b/"));
        r.missing(&qn("urn:x", "odd"));
        let xml = multistatus(&[r]);
        assert!(xml.contains(
            "<d:current-user-principal><d:href>/p/a&amp;b/</d:href></d:current-user-principal>"
        ));
        assert!(xml.contains("<x:odd xmlns:x=\"urn:x\"/>"));
        assert!(xml.contains("404 Not Found"));
    }
}
