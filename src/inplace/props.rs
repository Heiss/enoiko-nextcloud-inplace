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
//! * files: `oc:downloadURL` empty (no direct-download backend).
//! * folders: `nc:rich-workspace` empty (no `Readme.md` workspace yet), and
//!   `nc:creation_time` `0`, Nextcloud's own "unknown", the same value
//!   upstream writes for a file whose content claims no date.
//!
//! Called from upstream's `write_folder_response` / `write_file_response`
//! (one-line seams), so PROPFIND and REPORT answers stay identical.

use quick_xml::Writer;
use quick_xml::events::{BytesStart, Event};

use crate::interfaces::nextcloud::webdav_handler::write_text_element;

fn write_common<W: std::io::Write>(xml: &mut Writer<W>) -> Result<(), String> {
    write_text_element(xml, "nc:is-mount-root", "false")?;
    write_text_element(xml, "nc:lock", "")?;
    write_text_element(xml, "oc:data-fingerprint", "")?;
    write_text_element(xml, "nc:hidden", "false")?;
    xml.write_event(Event::Empty(BytesStart::new("nc:sharees")))
        .map_err(|e| e.to_string())?;
    write_text_element(xml, "oc:comments-unread", "0")
}

/// The extra properties of a collection.
pub fn write_folder_extras<W: std::io::Write>(xml: &mut Writer<W>) -> Result<(), String> {
    write_common(xml)?;
    write_text_element(xml, "nc:rich-workspace", "")?;
    write_text_element(xml, "nc:creation_time", "0")
}

/// The extra properties of a file.
pub fn write_file_extras<W: std::io::Write>(xml: &mut Writer<W>) -> Result<(), String> {
    write_common(xml)?;
    write_text_element(xml, "oc:downloadURL", "")
}

#[cfg(test)]
mod tests {
    use super::*;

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
        ] {
            assert!(folder.contains(both) && file.contains(both), "{both}");
        }
        assert!(folder.contains("<nc:rich-workspace>") && !file.contains("rich-workspace"));
        assert!(file.contains("<oc:downloadURL>") && !folder.contains("downloadURL"));
    }
}
