//! What the calendar and address-book homes share: privilege sets, the
//! request path split, and the per-collection prop rendering frame.

use axum::extract::Request;

use super::xml::{CALDAV, DAV, Value};

/// A privilege set as `(namespace, name)` pairs, rendered in
/// `current-user-privilege-set`.
pub type Privileges = &'static [(&'static str, &'static str)];

const RW: [(&str, &str); 10] = [
    (DAV, "bind"),
    (DAV, "read"),
    (DAV, "read-acl"),
    (DAV, "read-current-user-privilege-set"),
    (DAV, "unbind"),
    (DAV, "unlock"),
    (DAV, "write"),
    (DAV, "write-acl"),
    (DAV, "write-content"),
    (DAV, "write-properties"),
];

/// What a recipient may do with a writable address book: all but share it on.
pub const ADDRESSBOOK_SHARED_RW: Privileges = &[
    (DAV, "bind"),
    (DAV, "read"),
    (DAV, "read-acl"),
    (DAV, "read-current-user-privilege-set"),
    (DAV, "unbind"),
    (DAV, "unlock"),
    (DAV, "write"),
    (DAV, "write-content"),
    (DAV, "write-properties"),
];
/// The same for one they may only read.
pub const ADDRESSBOOK_SHARED_RO: Privileges = &[
    (DAV, "read"),
    (DAV, "read-acl"),
    (DAV, "read-current-user-privilege-set"),
];
/// A calendar shared with the caller, writable.
pub const CALENDAR_SHARED_RW: Privileges = &[
    (DAV, "bind"),
    (DAV, "read"),
    (DAV, "read-acl"),
    (DAV, "read-current-user-privilege-set"),
    (DAV, "unbind"),
    (DAV, "unlock"),
    (DAV, "write"),
    (DAV, "write-content"),
    (DAV, "write-properties"),
    (CALDAV, "read-free-busy"),
];
/// The two homes and a writable address book (Nextcloud 35).
pub const HOME: Privileges = &RW;
/// Address-book home and calendar trashbin: `all` on top.
pub const HOME_ALL: Privileges = &[
    (DAV, "all"),
    (DAV, "bind"),
    (DAV, "read"),
    (DAV, "read-acl"),
    (DAV, "read-current-user-privilege-set"),
    (DAV, "unbind"),
    (DAV, "unlock"),
    (DAV, "write"),
    (DAV, "write-acl"),
    (DAV, "write-content"),
    (DAV, "write-properties"),
];
/// A calendar the caller may write.
pub const CALENDAR_RW: Privileges = &[
    (DAV, "bind"),
    (DAV, "read"),
    (DAV, "read-acl"),
    (DAV, "read-current-user-privilege-set"),
    (DAV, "unbind"),
    (DAV, "unlock"),
    (DAV, "write"),
    (DAV, "write-acl"),
    (DAV, "write-content"),
    (DAV, "write-properties"),
    (CALDAV, "read-free-busy"),
];
/// A calendar the caller may only read (also `contact_birthdays`).
pub const CALENDAR_RO: Privileges = &[
    (DAV, "read"),
    (DAV, "read-acl"),
    (DAV, "read-current-user-privilege-set"),
    (DAV, "write-properties"),
    (CALDAV, "read-free-busy"),
];
/// The system address book.
pub const ADDRESSBOOK_RO: Privileges = &[
    (DAV, "read"),
    (DAV, "read-acl"),
    (DAV, "read-current-user-privilege-set"),
    (DAV, "write-properties"),
];

pub fn privilege_set(p: Privileges) -> Value {
    let mut x = String::new();
    for (ns, name) in p {
        let prefix = if *ns == CALDAV { "cal" } else { "d" };
        x.push_str(&format!("<d:privilege><{prefix}:{name}/></d:privilege>"));
    }
    Value::Xml(x)
}

/// The path below `<prefix>` as decoded segments, refusing a segment that
/// decodes to a separator (#315) or a dot segment.
pub fn segments_after(req: &Request, prefix: &str) -> Option<Vec<String>> {
    let path = req.uri().path();
    let at = path.find(prefix)? + prefix.len();
    let mut out = Vec::new();
    for raw in path[at..].split('/').filter(|s| !s.is_empty()) {
        let seg = urlencoding::decode(raw).ok()?.into_owned();
        if seg.contains('/') || seg.contains('\\') || seg == "." || seg == ".." {
            return None;
        }
        out.push(seg);
    }
    Some(out)
}
