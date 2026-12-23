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
    /// Props with another status (PROPPATCH failures), e.g. `403 Forbidden`.
    other: Vec<(QualifiedName, &'static str)>,
}

impl Response {
    pub fn new(href: impl Into<String>) -> Self {
        Self {
            href: href.into(),
            found: Vec::new(),
            missing: Vec::new(),
            other: Vec::new(),
        }
    }

    pub fn with_status(&mut self, name: &QualifiedName, status: &'static str) {
        self.other.push((name.clone(), status));
    }

    pub fn found(&mut self, name: &QualifiedName, value: Value) {
        self.found.push((name.clone(), value));
    }

    pub fn missing(&mut self, name: &QualifiedName) {
        self.missing.push(name.clone());
    }

    /// This response alone, for appending to a multistatus built elsewhere.
    pub fn to_xml(&self) -> String {
        let mut out = String::new();
        self.render(&mut out);
        out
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
        let mut statuses: Vec<&str> = Vec::new();
        for (_, s) in &self.other {
            if !statuses.contains(s) {
                statuses.push(s);
            }
        }
        for status in statuses {
            out.push_str("<d:propstat><d:prop>");
            for (name, _) in self.other.iter().filter(|(_, s)| *s == status) {
                element(out, name, &Value::Empty);
            }
            out.push_str("</d:prop><d:status>HTTP/1.1 ");
            out.push_str(status);
            out.push_str("</d:status></d:propstat>");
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

/// One property a PROPPATCH body sets (`Some(text)`) or removes (`None`),
/// in document order.
pub type PropUpdate = (QualifiedName, Option<String>);

/// Parse a PROPPATCH body. `None` when it is not well-formed XML.
///
/// Parsed here rather than with upstream's PROPPATCH parser, which trims
/// text around entity references (`Final &amp; done` came back as
/// `Final&done`). A property's value is its text content, trimmed at the
/// ends only; nested markup inside a value is not kept (no Nextcloud
/// property this layer handles has any).
pub fn proppatch(body: &[u8]) -> Option<Vec<PropUpdate>> {
    use quick_xml::events::Event;
    use quick_xml::name::ResolveResult;
    let mut reader = quick_xml::NsReader::from_reader(body);
    let mut buf = Vec::new();
    let mut out = Vec::new();
    // set | remove, then prop, then the property itself.
    let mut remove = false;
    let mut in_prop = false;
    let mut current: Option<(QualifiedName, u32)> = None;
    let mut text = String::new();
    let name_of = |r: &quick_xml::NsReader<&[u8]>, n: quick_xml::name::QName| {
        let (ns, local) = r.resolver().resolve_element(n);
        let ns = match ns {
            ResolveResult::Bound(n) => String::from_utf8_lossy(n.as_ref()).into_owned(),
            _ => String::new(),
        };
        QualifiedName::new(&ns, &String::from_utf8_lossy(local.as_ref()).into_owned())
    };
    loop {
        match reader.read_event_into(&mut buf).ok()? {
            Event::Start(e) => match current.as_mut() {
                Some((_, depth)) => *depth += 1,
                None if in_prop => {
                    current = Some((name_of(&reader, e.name()), 1));
                    text.clear();
                }
                None => {
                    let n = name_of(&reader, e.name());
                    if n.namespace == DAV {
                        match n.name.as_str() {
                            "set" => remove = false,
                            "remove" => remove = true,
                            "prop" => in_prop = true,
                            _ => {}
                        }
                    }
                }
            },
            Event::Empty(e) if in_prop && current.is_none() => {
                let n = name_of(&reader, e.name());
                out.push((n, (!remove).then(String::new)));
            }
            Event::Text(t) if current.is_some() => text.push_str(&t.decode().ok()?),
            Event::CData(t) if current.is_some() => {
                text.push_str(std::str::from_utf8(&t).ok()?);
            }
            Event::GeneralRef(r) if current.is_some() => {
                if let Ok(Some(c)) = r.resolve_char_ref() {
                    text.push(c);
                } else {
                    text.push(match r.decode().ok()?.as_ref() {
                        "amp" => '&',
                        "lt" => '<',
                        "gt" => '>',
                        "apos" => '\'',
                        "quot" => '"',
                        _ => return None,
                    });
                }
            }
            Event::End(e) => match current.take() {
                Some((n, 1)) => {
                    out.push((n, (!remove).then(|| text.trim().to_owned())));
                }
                Some((n, depth)) => current = Some((n, depth - 1)),
                None => {
                    if name_of(&reader, e.name()).name == "prop" {
                        in_prop = false;
                    }
                }
            },
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    Some(out)
}

/// Whether an XML body has an element of that name anywhere.
pub fn mentions(body: &[u8], ns: &str, name: &str) -> bool {
    !elements(body, ns, name).is_empty()
}

/// The `name` attribute of every element `ns`:`name` in an XML body, up to
/// where the body stops being well-formed.
pub fn elements(body: &[u8], ns: &str, name: &str) -> Vec<Option<String>> {
    use quick_xml::events::Event;
    use quick_xml::name::{Namespace, ResolveResult};
    let mut reader = quick_xml::NsReader::from_reader(body);
    let mut buf = Vec::new();
    let mut out = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e) | Event::Empty(e)) => {
                let (found, local) = reader.resolver().resolve_element(e.name());
                if found == ResolveResult::Bound(Namespace(ns.as_bytes()))
                    && local.as_ref() == name.as_bytes()
                {
                    let name = e.try_get_attribute("name").ok().flatten();
                    out.push(name.map(|a| String::from_utf8_lossy(&a.value).into_owned()));
                }
            }
            Ok(Event::Eof) | Err(_) => return out,
            Ok(_) => {}
        }
        buf.clear();
    }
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

    #[test]
    fn proppatch_keeps_entities_and_order() {
        let body = br#"<d:propertyupdate xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">
            <d:set><d:prop><oc:display-name> Final &amp; done </oc:display-name><oc:empty/></d:prop></d:set>
            <d:remove><d:prop><oc:gone/></d:prop></d:remove></d:propertyupdate>"#;
        let got = proppatch(body).unwrap();
        assert_eq!(
            got,
            vec![
                (qn(OC, "display-name"), Some("Final & done".to_owned())),
                (qn(OC, "empty"), Some(String::new())),
                (qn(OC, "gone"), None),
            ]
        );
        assert!(proppatch(b"<d:propertyupdate").is_none());
    }
}
