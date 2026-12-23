//! Contacts are read back as they were written.
//!
//! Upstream stores the vCard a client sent (`carddav.contacts.vcard`) but
//! answers with one rebuilt from the few columns it indexes. Photos,
//! birthdays, categories and every `X-` property were missing from the
//! answer, and gone for good as soon as a phone saved the contact again.
//! This layer puts the stored card into `GET` bodies and into the
//! `address-data` of a multistatus. Like Nextcloud, it hands a vCard 4.0 to
//! clients that did not ask for 4.0 as 3.0.
//!
//! Decision: `inplace/docs/decisions/nc-vcards-as-written.md`.

use std::collections::{HashMap, HashSet};

use sqlx::PgPool;
use uuid::Uuid;

use super::vcal_header::{find_response_end, find_response_start, href_of, xml_escape};

/// The stored cards of a book, by UID. Upstream names a card `<UID>.vcf`.
pub async fn load(pool: &PgPool, book: Uuid, uids: &[String]) -> HashMap<String, String> {
    if uids.is_empty() {
        return HashMap::new();
    }
    sqlx::query_as::<_, (String, String)>(
        "SELECT uid, vcard FROM carddav.contacts
          WHERE address_book_id = $1 AND uid = ANY($2) AND vcard <> ''",
    )
    .bind(book)
    .bind(uids)
    .fetch_all(pool)
    .await
    .map(|rows| rows.into_iter().collect())
    .unwrap_or_else(|e| {
        tracing::warn!(target: "oxicloud::inplace", book = %book, error = %e,
            "stored vCards not loaded; upstream's reduced ones are served");
        HashMap::new()
    })
}

/// The UID a card's file name stands for.
pub fn uid_of(name: &str) -> &str {
    name.strip_suffix(".vcf").unwrap_or(name)
}

/// Whether an `Accept` header, or the `address-data` element of a REPORT,
/// asks for vCard 4.0.
pub fn wants_v4(request: &str) -> bool {
    let r = request.replace([' ', '\'', '"'], "").to_ascii_lowercase();
    r.contains("version=4.0")
}

/// The card to answer with.
pub fn render(stored: &str, v4: bool) -> String {
    if v4 { stored.to_owned() } else { to_v3(stored) }
}

/// Put the stored cards into the `address-data` of a multistatus. `name_of`
/// maps a `<href>` to the card's name.
pub fn restore_multistatus(
    xml: &str,
    cards: &HashMap<String, String>,
    v4: bool,
    name_of: impl Fn(&str) -> Option<String>,
) -> String {
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml;
    while let Some(at) = find_response_start(rest) {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let end = find_response_end(rest).unwrap_or(rest.len());
        let (block, tail) = rest.split_at(end);
        let card = href_of(block)
            .and_then(|h| name_of(&h))
            .and_then(|n| cards.get(uid_of(&n)));
        match (card, address_data(block)) {
            (Some(card), Some((from, to))) => {
                out.push_str(&block[..from]);
                out.push_str(&xml_escape(&render(card, v4)));
                out.push_str(&block[to..]);
            }
            _ => out.push_str(block),
        }
        rest = tail;
    }
    out.push_str(rest);
    out
}

/// Where the text of `<x:address-data>` starts and ends.
fn address_data(block: &str) -> Option<(usize, usize)> {
    const OPEN: &str = "address-data>";
    let from = block.find(OPEN)? + OPEN.len();
    let to = from + block[from..].find("</")?;
    Some((from, to))
}

/// A card's content lines, unfolded.
fn lines(card: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in card.split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        match (raw.strip_prefix([' ', '\t']), out.last_mut()) {
            (Some(more), Some(last)) => last.push_str(more),
            _ if raw.is_empty() => {}
            _ => out.push(raw.to_owned()),
        }
    }
    out
}

/// Write one content line, folded at 75 bytes on character boundaries.
fn push_folded(out: &mut String, line: &str) {
    let mut width = 0;
    for c in line.chars() {
        if width + c.len_utf8() > 75 {
            out.push_str("\r\n ");
            width = 1;
        }
        out.push(c);
        width += c.len_utf8();
    }
    out.push_str("\r\n");
}

/// `[group.]NAME[;params]:value`. The name is upper-cased.
struct Line<'a> {
    group: &'a str,
    name: String,
    params: Vec<&'a str>,
    value: &'a str,
}

fn parse(line: &str) -> Option<Line<'_>> {
    // Neither separator counts inside a quoted parameter value.
    let mut quoted = false;
    let mut cuts = Vec::new();
    let mut colon = None;
    for (i, c) in line.char_indices() {
        match c {
            '"' => quoted = !quoted,
            ';' if !quoted => cuts.push(i),
            ':' if !quoted => {
                colon = Some(i);
                break;
            }
            _ => {}
        }
    }
    let colon = colon?;
    let head_end = cuts.first().copied().unwrap_or(colon);
    let (group, name) = match line[..head_end].rsplit_once('.') {
        Some((g, n)) => (g, n),
        None => ("", &line[..head_end]),
    };
    cuts.push(colon);
    Some(Line {
        group,
        name: name.trim().to_ascii_uppercase(),
        params: cuts.windows(2).map(|w| &line[w[0] + 1..w[1]]).collect(),
        value: &line[colon + 1..],
    })
}

/// vCard 4.0 → 3.0 by the rules of the converter Nextcloud uses
/// (sabre/vobject `VCardConverter`). Any other version passes unchanged.
fn to_v3(card: &str) -> String {
    let all = lines(card);
    let is_v4 = all
        .iter()
        .any(|l| l.trim().eq_ignore_ascii_case("VERSION:4.0"));
    if !is_v4 {
        return card.to_owned();
    }
    let mut out = String::with_capacity(card.len());
    let mut items = 0;
    // The groups the card uses already.
    let groups: HashSet<String> = all
        .iter()
        .filter_map(|l| Some(l.split_once('.')?.0.to_ascii_lowercase()))
        .collect();
    for raw in &all {
        let Some(l) = parse(raw) else {
            push_folded(&mut out, raw);
            continue;
        };
        let mut name = l.name.clone();
        let mut value = l.value.to_owned();
        let mut params: Vec<String> = Vec::new();
        let mut preferred = false;
        for p in &l.params {
            match p.split_once('=') {
                Some((key, v)) if key.eq_ignore_ascii_case("PREF") => preferred |= v == "1",
                _ => params.push((*p).to_owned()),
            }
        }
        if preferred {
            let kind = params
                .iter_mut()
                .find(|p| p.to_ascii_uppercase().starts_with("TYPE=") && !p.contains('"'));
            match kind {
                Some(p) => p.push_str(",PREF"),
                None => params.push("TYPE=PREF".into()),
            }
        }
        match name.as_str() {
            "VERSION" => value = "3.0".into(),
            "PHOTO" | "LOGO" | "SOUND" => {
                if let Some((mime, data)) = value
                    .strip_prefix("data:")
                    .and_then(|v| v.split_once(";base64,"))
                {
                    params.retain(|p| !p.to_ascii_uppercase().starts_with("VALUE="));
                    params.push("ENCODING=b".into());
                    let kind = match mime.split(';').next().unwrap_or_default() {
                        "image/jpeg" => Some("JPEG"),
                        "image/png" => Some("PNG"),
                        "image/gif" => Some("GIF"),
                        _ => None,
                    };
                    params.extend(kind.map(|k| format!("TYPE={k}")));
                    value = data.to_owned();
                }
            }
            "BDAY" | "ANNIVERSARY" => {
                // vCard 3.0 has no date without a year; Apple's way out.
                if let Some(md) = value.strip_prefix("--") {
                    let md: String = md.chars().filter(char::is_ascii_digit).collect();
                    if md.len() == 4 {
                        value = format!("1604-{}-{}", &md[..2], &md[2..]);
                        params.push("X-APPLE-OMIT-YEAR=1604".into());
                    }
                }
                if name == "ANNIVERSARY" {
                    name = "X-ANNIVERSARY".into();
                    params.retain(|p| !p.to_ascii_uppercase().starts_with("VALUE="));
                    params.push("VALUE=DATE-AND-OR-TIME".into());
                    loop {
                        items += 1;
                        if !groups.contains(&format!("item{items}")) {
                            break;
                        }
                    }
                    push_folded(
                        &mut out,
                        &format!("ITEM{items}.X-ABDATE;VALUE=DATE-AND-OR-TIME:{value}"),
                    );
                    push_folded(
                        &mut out,
                        &format!("ITEM{items}.X-ABLABEL:_$!<Anniversary>!$_"),
                    );
                }
            }
            "KIND" => match value.to_ascii_lowercase().as_str() {
                "individual" => continue,
                "org" => (name, value) = ("X-ABSHOWAS".into(), "COMPANY".into()),
                "group" => (name, value) = ("X-ADDRESSBOOKSERVER-KIND".into(), "GROUP".into()),
                _ => {}
            },
            "MEMBER" => name = "X-ADDRESSBOOKSERVER-MEMBER".into(),
            _ => {}
        }
        let mut line = String::new();
        if !l.group.is_empty() {
            line.push_str(l.group);
            line.push('.');
        }
        line.push_str(&name);
        for p in &params {
            line.push(';');
            line.push_str(p);
        }
        line.push(':');
        line.push_str(&value);
        push_folded(&mut out, &line);
    }
    out
}

/// A contact edited in the web interface gets its vCard rebuilt from
/// upstream's columns. Carry over from `old` what those columns never held.
pub fn keep_unknown(old: &str, rebuilt: &str) -> String {
    /// Read into columns by upstream's parser, in exactly this spelling:
    /// what is missing in `rebuilt` was deleted by the user.
    const PARSED: [&str; 8] = [
        "FN:", "N:", "EMAIL", "TEL", "ADR", "ORG:", "TITLE:", "NOTE:",
    ];
    /// At most one per card: `rebuilt` wins.
    const SINGLE: [&str; 9] = [
        "FN",
        "N",
        "ORG",
        "TITLE",
        "NOTE",
        "NICKNAME",
        "BDAY",
        "ANNIVERSARY",
        "PHOTO",
    ];
    const FRAME: [&str; 5] = ["BEGIN", "END", "VERSION", "UID", "REV"];

    let Some(end) = rebuilt.rfind("END:VCARD") else {
        return rebuilt.to_owned();
    };
    let present: Vec<String> = lines(rebuilt)
        .iter()
        .filter_map(|l| parse(l).map(|l| l.name))
        .collect();
    let mut out = rebuilt[..end].to_owned();
    for raw in lines(&to_v3(old)) {
        let Some(l) = parse(&raw) else { continue };
        let replaced = PARSED.iter().any(|p| raw.starts_with(p))
            || FRAME.contains(&l.name.as_str())
            || (SINGLE.contains(&l.name.as_str()) && present.contains(&l.name));
        if !replaced {
            push_folded(&mut out, &raw);
        }
    }
    out.push_str(&rebuilt[end..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_label_takes_a_group_that_is_free() {
        let card = "BEGIN:VCARD\r\nVERSION:4.0\r\nItem1.TEL:1\r\nitem2.TEL:2\r\n\
                    ANNIVERSARY:20100607\r\nANNIVERSARY:20110607\r\nEND:VCARD\r\n";
        let v3 = to_v3(card);
        assert!(
            v3.contains("ITEM3.X-ABDATE") && v3.contains("ITEM4.X-ABDATE"),
            "{v3}"
        );
        assert!(!v3.contains("ITEM1.") && !v3.contains("ITEM2."), "{v3}");
    }

    const V4: &str = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:a\r\nFN:Ann\r\n\
        TEL;TYPE=cell;PREF=1:+49 1\r\nPHOTO:data:image/png;base64,iVBO\r\n Rw0K\r\n\
        BDAY:--0102\r\nANNIVERSARY:20100607\r\nKIND:individual\r\nX-FOO;X=\"a:b;c\":d\r\nEND:VCARD\r\n";

    #[test]
    fn v4_is_answered_as_v3_unless_asked_for() {
        assert_eq!(render(V4, true), V4);
        assert_eq!(
            render(V4, false),
            "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:a\r\nFN:Ann\r\nTEL;TYPE=cell,PREF:+49 1\r\n\
             PHOTO;ENCODING=b;TYPE=PNG:iVBORw0K\r\nBDAY;X-APPLE-OMIT-YEAR=1604:1604-01-02\r\n\
             ITEM1.X-ABDATE;VALUE=DATE-AND-OR-TIME:20100607\r\n\
             ITEM1.X-ABLABEL:_$!<Anniversary>!$_\r\nX-ANNIVERSARY;VALUE=DATE-AND-OR-TIME:20100607\r\n\
             X-FOO;X=\"a:b;c\":d\r\nEND:VCARD\r\n"
        );
        // 3.0 is handed out byte for byte, odd line ends and all.
        let v3 = "BEGIN:VCARD\nVERSION:3.0\nPHOTO;ENCODING=b:xx\nEND:VCARD";
        assert_eq!(render(v3, false), v3);
    }

    #[test]
    fn version_4_has_to_be_asked_for() {
        assert!(wants_v4("text/vcard; version=4.0"));
        assert!(wants_v4(
            "<C:address-data content-type='text/vcard' version='4.0'/>"
        ));
        assert!(!wants_v4("*/*"));
        assert!(!wants_v4("<?xml version=\"1.0\"?><C:address-data/>"));
    }

    #[test]
    fn long_lines_are_folded_between_characters() {
        let mut out = String::new();
        let line = format!("NOTE:{}", "ü".repeat(100));
        push_folded(&mut out, &line);
        assert!(out.split("\r\n").all(|l| l.len() <= 75));
        assert_eq!(lines(&out), [line]);
    }

    // Caught by the importer suite: the photo, birthday and categories of
    // every contact were missing when a phone read it back.
    #[test]
    fn multistatus_carries_the_stored_card() {
        let xml = "<D:multistatus><D:response><D:href>/b/a.vcf</D:href><D:prop><CR:address-data>\
                   BEGIN:VCARD short</CR:address-data></D:prop></D:response>\
                   <D:response><D:href>/b/z.vcf</D:href><CR:address-data>kept</CR:address-data>\
                   </D:response></D:multistatus>";
        let cards = [(
            "a".to_owned(),
            "BEGIN:VCARD\r\nVERSION:3.0\r\nNOTE:<&>\r\nEND:VCARD\r\n".to_owned(),
        )]
        .into();
        let out = restore_multistatus(xml, &cards, false, |h| {
            h.strip_prefix("/b/").map(str::to_owned)
        });
        assert!(out.contains("<CR:address-data>BEGIN:VCARD\r\nVERSION:3.0\r\nNOTE:&lt;&amp;&gt;"));
        assert!(!out.contains("short") && out.contains(">kept<"));
    }

    // The same loss through the web interface: editing a name rebuilt the
    // card from columns that have no photo.
    #[test]
    fn editing_a_contact_keeps_what_the_editor_does_not_know() {
        let old = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:a\r\nFN:Ann\r\nEMAIL:gone@example.com\r\n\
                   item1.EMAIL:kept@example.com\r\nitem1.X-ABLabel:Club\r\nBDAY:19800102\r\n\
                   PHOTO;ENCODING=b;TYPE=PNG:iVBO\r\nCATEGORIES:Family\r\nEND:VCARD\r\n";
        let rebuilt = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:a\r\nFN:Anna\r\nEND:VCARD\r\n";
        assert_eq!(
            keep_unknown(old, rebuilt),
            "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:a\r\nFN:Anna\r\nitem1.EMAIL:kept@example.com\r\n\
             item1.X-ABLabel:Club\r\nBDAY:19800102\r\nPHOTO;ENCODING=b;TYPE=PNG:iVBO\r\n\
             CATEGORIES:Family\r\nEND:VCARD\r\n"
        );
    }
}
