//! Nextcloud file properties upstream's PROPFIND writer does not answer.
//!
//! Nextcloud 35.0.4 answers every one of these with 200 to the property set
//! its desktop and Android clients request; upstream left them out, which a
//! client reads as "absent". The values are the ones the reference instance
//! gives for an unshared, unlocked file on the user's own storage, which is
//! all Enoiko has on this surface:
//!
//! * `nc:is-mount-root` `false`: no item is the root of a mount here.
//! * `nc:lock` empty: not locked (`files_lock` semantics).
//! * `oc:data-fingerprint` empty: Nextcloud only sets it after a backup
//!   restore; empty means "no restore happened".
//! * `nc:hidden` `false`, `nc:sharees` empty, `oc:comments-unread` `0`.
//! * `nc:share-attributes` `[]`: shares here carry no attributes (no
//!   "download disabled" on user shares); `nc:is-federated` empty: no
//!   federation; `oc:tags` empty: the old per-user tags are not kept.
//! * files: `oc:downloadURL` empty (no direct-download backend).
//! * folders: `nc:rich-workspace` and `nc:rich-workspace-file` empty
//!   (`super::rich_workspace` fills in the `Readme.md` when asked), and
//!   `nc:creation_time` `0`, Nextcloud's own "unknown", the same value
//!   upstream writes for a file whose content claims no date.
//!
//! Called from upstream's `write_folder_response` / `write_file_response`
//! (one-line seams), so PROPFIND and REPORT answers stay identical.
//!
//! [`write_dead_props`] replaces upstream's dead-property block on this
//! surface: upstream's writer is shared with native WebDAV, whose documents
//! declare `xmlns:D`, and wrote `<D:propstat>` into Nextcloud documents that
//! declare only `xmlns:d`. A namespace-aware parser rejects the whole
//! multistatus ("undeclared namespace prefix", litmus `props`) as soon as a
//! file carries one dead property.

use quick_xml::Writer;
use quick_xml::events::{BytesEnd, BytesStart, BytesText, Event};

use crate::application::adapters::webdav_adapter::QualifiedName;

use crate::interfaces::nextcloud::webdav_handler::write_text_element;

fn write_common<W: std::io::Write>(xml: &mut Writer<W>) -> Result<(), String> {
    write_text_element(xml, "nc:is-mount-root", "false")?;
    write_text_element(xml, "nc:lock", "")?;
    write_text_element(xml, "oc:data-fingerprint", "")?;
    write_text_element(xml, "nc:hidden", "false")?;
    xml.write_event(Event::Empty(BytesStart::new("nc:sharees")))
        .map_err(|e| e.to_string())?;
    write_text_element(xml, "oc:comments-unread", "0")?;
    write_text_element(xml, "nc:share-attributes", "[]")?;
    write_text_element(xml, "nc:is-federated", "")?;
    xml.write_event(Event::Empty(BytesStart::new("oc:tags")))
        .map_err(|e| e.to_string())
}

/// The extra properties of a collection.
pub fn write_folder_extras<W: std::io::Write>(xml: &mut Writer<W>) -> Result<(), String> {
    write_common(xml)?;
    write_text_element(xml, "nc:rich-workspace", "")?;
    write_text_element(xml, "nc:rich-workspace-file", "")?;
    write_text_element(xml, "nc:creation_time", "0")
}

/// The extra properties of a file.
pub fn write_file_extras<W: std::io::Write>(xml: &mut Writer<W>) -> Result<(), String> {
    write_common(xml)?;
    write_text_element(xml, "oc:downloadURL", "")
}

/// The dead-property propstat of one response, in the `d:` prefix the
/// Nextcloud documents declare. Nothing when there are none.
pub fn write_dead_props<W: std::io::Write>(
    xml: &mut Writer<W>,
    dead_props: &[(QualifiedName, Option<String>)],
) -> Result<(), String> {
    // Answered with the other photo properties (`dav::photo_props`): the
    // clients look for it in the first propstat, by its usual prefix.
    let dead_props: Vec<_> = dead_props
        .iter()
        .filter(|(name, _)| name.name != super::dav::live_photos::PROPERTY)
        .collect();
    if dead_props.is_empty() {
        return Ok(());
    }
    let ev = |xml: &mut Writer<W>, e: Event| xml.write_event(e).map_err(|e| e.to_string());
    ev(xml, Event::Start(BytesStart::new("d:propstat")))?;
    ev(xml, Event::Start(BytesStart::new("d:prop")))?;
    for (name, value) in dead_props {
        // An empty namespace is the null namespace: unprefixed, since the
        // Nextcloud documents declare no default namespace.
        let tag = if name.namespace.is_empty() {
            name.name.clone()
        } else {
            format!("X:{}", name.name)
        };
        let mut start = BytesStart::new(tag.as_str());
        if !name.namespace.is_empty() {
            start.push_attribute(("xmlns:X", name.namespace.as_str()));
        }
        match value {
            Some(v) if !v.is_empty() => {
                ev(xml, Event::Start(start))?;
                ev(xml, Event::Text(BytesText::new(v)))?;
                ev(xml, Event::End(BytesEnd::new(tag.as_str())))?;
            }
            _ => ev(xml, Event::Empty(start))?,
        }
    }
    ev(xml, Event::End(BytesEnd::new("d:prop")))?;
    write_text_element(xml, "d:status", "HTTP/1.1 200 OK")?;
    ev(xml, Event::End(BytesEnd::new("d:propstat")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression: upstream's shared writer emitted `<D:propstat>` into a
    /// document declaring only `xmlns:d`, which strict parsers reject.
    #[test]
    fn dead_props_use_the_declared_prefix() {
        let mut xml = Writer::new(Vec::new());
        let props = vec![
            (
                QualifiedName::new("http://example.com/neon/litmus/", "prop0"),
                Some("v & w".into()),
            ),
            (QualifiedName::new("", "nullns"), None),
        ];
        write_dead_props(&mut xml, &props).unwrap();
        let out = String::from_utf8(xml.into_inner()).unwrap();
        assert!(!out.contains("D:"), "{out}");
        assert!(out.starts_with("<d:propstat><d:prop>"), "{out}");
        assert!(
            out.contains(
                "<X:prop0 xmlns:X=\"http://example.com/neon/litmus/\">v &amp; w</X:prop0>"
            )
        );
        assert!(out.contains("<nullns/>"));
    }

    fn render(f: fn(&mut Writer<Vec<u8>>) -> Result<(), String>) -> String {
        let mut xml = Writer::new(Vec::new());
        f(&mut xml).unwrap();
        String::from_utf8(xml.into_inner()).unwrap()
    }

    #[test]
    fn folder_and_file_extras_differ_only_where_nextcloud_does() {
        let folder = render(write_folder_extras);
        let file = render(write_file_extras);
        for both in [
            "<nc:is-mount-root>false<",
            "<nc:lock></nc:lock>",
            "<nc:sharees/>",
            "<nc:share-attributes>[]<",
            "<oc:tags/>",
        ] {
            assert!(folder.contains(both) && file.contains(both), "{both}");
        }
        assert!(folder.contains("<nc:rich-workspace>") && !file.contains("rich-workspace"));
        assert!(file.contains("<oc:downloadURL>") && !folder.contains("downloadURL"));
    }
}
