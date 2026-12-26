//! An iCalendar object as a tree that can be changed and written again
//! (RFC 5545 §3.1). Lines that nobody touches keep their text.

/// `NAME;PARAM=value:value`.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub name: String,
    /// Names in capitals; values as written, quotes included.
    pub params: Vec<(String, String)>,
    pub value: String,
}

impl Line {
    pub fn new(name: &str, value: impl Into<String>) -> Self {
        Self {
            name: name.to_owned(),
            params: Vec::new(),
            value: value.into(),
        }
    }

    pub fn read(line: &str) -> Option<Self> {
        let mut parts: Vec<&str> = Vec::new();
        let (mut quoted, mut from, mut value) = (false, 0, None);
        for (i, c) in line.char_indices() {
            match c {
                '"' => quoted = !quoted,
                ';' | ':' if !quoted => {
                    parts.push(&line[from..i]);
                    from = i + 1;
                    if c == ':' {
                        value = Some(&line[from..]);
                        break;
                    }
                }
                _ => {}
            }
        }
        let mut parts = parts.into_iter();
        Some(Self {
            name: parts.next()?.to_ascii_uppercase(),
            params: parts
                .map(|p| {
                    let (k, v) = p.split_once('=').unwrap_or((p, ""));
                    (k.to_ascii_uppercase(), v.to_owned())
                })
                .collect(),
            value: value?.to_owned(),
        })
    }

    /// The value as people read it.
    pub fn text(&self) -> String {
        let mut out = String::new();
        let mut chars = self.value.chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' => match chars.next() {
                    Some('n' | 'N') => out.push('\n'),
                    Some(c) => out.push(c),
                    None => {}
                },
                c => out.push(c),
            }
        }
        out
    }

    /// A parameter without its quotes.
    pub fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.trim_matches('"'))
    }

    pub fn drop_param(&mut self, name: &str) {
        self.params.retain(|(k, _)| k != name);
    }

    pub fn set_param(&mut self, name: &str, value: &str) {
        match self.params.iter_mut().find(|(k, _)| k == name) {
            Some((_, v)) => *v = value.to_owned(),
            None => self.params.push((name.to_owned(), value.to_owned())),
        }
    }

    /// The person an `ORGANIZER` or `ATTENDEE` line names, to compare by.
    pub fn who(&self) -> String {
        self.value.trim().to_lowercase()
    }

    pub fn write(&self, out: &mut String) {
        let mut line = self.name.clone();
        for (k, v) in &self.params {
            line.push(';');
            line.push_str(k);
            line.push('=');
            line.push_str(v);
        }
        line.push(':');
        line.push_str(&self.value);
        // At most 75 octets a line, folded between characters.
        let mut room = 75;
        for c in line.chars() {
            if c.len_utf8() > room {
                out.push_str("\r\n ");
                room = 74;
            }
            room -= c.len_utf8();
            out.push(c);
        }
        out.push_str("\r\n");
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Part {
    pub name: String,
    pub lines: Vec<Line>,
    pub parts: Vec<Part>,
}

/// Deeper than anything iCalendar has.
const DEPTH: usize = 8;

impl Part {
    /// The `VCALENDAR` in `text`.
    pub fn read(text: &str) -> Option<Self> {
        let mut unfolded: Vec<String> = Vec::new();
        for raw in text.split('\n') {
            let raw = raw.strip_suffix('\r').unwrap_or(raw);
            match (raw.strip_prefix([' ', '\t']), unfolded.last_mut()) {
                (Some(more), Some(last)) => last.push_str(more),
                _ => unfolded.push(raw.to_owned()),
            }
        }
        let mut open: Vec<Part> = Vec::new();
        for line in unfolded.iter().filter_map(|l| Line::read(l)) {
            match line.name.as_str() {
                "BEGIN" if open.len() < DEPTH => open.push(Part {
                    name: line.value.trim().to_ascii_uppercase(),
                    ..Part::default()
                }),
                "BEGIN" => return None,
                "END" => {
                    let done = open.pop()?;
                    if !done.name.eq_ignore_ascii_case(line.value.trim()) {
                        return None;
                    }
                    match open.last_mut() {
                        Some(outer) => outer.parts.push(done),
                        None => return (done.name == "VCALENDAR").then_some(done),
                    }
                }
                _ => open.last_mut()?.lines.push(line),
            }
        }
        None
    }

    pub fn write(&self) -> String {
        let mut out = String::new();
        self.write_to(&mut out);
        out
    }

    fn write_to(&self, out: &mut String) {
        Line::new("BEGIN", self.name.as_str()).write(out);
        for l in &self.lines {
            l.write(out);
        }
        for p in &self.parts {
            p.write_to(out);
        }
        Line::new("END", self.name.as_str()).write(out);
    }

    pub fn line(&self, name: &str) -> Option<&Line> {
        self.lines.iter().find(|l| l.name == name)
    }

    pub fn value(&self, name: &str) -> Option<&str> {
        self.line(name).map(|l| l.value.as_str())
    }

    /// A text value as people read it.
    pub fn text(&self, name: &str) -> String {
        self.line(name).map(Line::text).unwrap_or_default()
    }

    pub fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Line> {
        self.lines.iter().filter(move |l| l.name == name)
    }

    pub fn drop(&mut self, name: &str) {
        self.lines.retain(|l| l.name != name);
    }

    /// Put `line` where the first of its name was, or at the end.
    pub fn set(&mut self, line: Line) {
        match self.lines.iter_mut().find(|l| l.name == line.name) {
            Some(old) => *old = line,
            None => self.lines.push(line),
        }
    }

    pub fn events(&self) -> impl Iterator<Item = &Part> {
        self.parts.iter().filter(|p| p.name == "VEVENT")
    }

    pub fn events_mut(&mut self) -> impl Iterator<Item = &mut Part> {
        self.parts.iter_mut().filter(|p| p.name == "VEVENT")
    }

    /// Which occurrence of its series an event is about; the series itself
    /// is `None`.
    pub fn occurrence(&self) -> Option<&str> {
        self.value("RECURRENCE-ID")
    }

    /// One object from the rows it is stored in: every event, and each time
    /// zone once.
    pub fn joined(rows: &[String]) -> Option<Self> {
        let mut all: Option<Part> = None;
        for row in rows {
            let part = Part::read(row).or_else(|| {
                Part::read(&format!(
                    "BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{row}\r\nEND:VCALENDAR\r\n"
                ))
            })?;
            let Some(all) = &mut all else {
                all = Some(part);
                continue;
            };
            for p in part.parts {
                if p.name != "VTIMEZONE" || !all.parts.contains(&p) {
                    all.parts.push(p);
                }
            }
        }
        all
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:a\r\n\
        SUMMARY;X=\"a:b;c\":Two\\, three\\nfour\r\nATTENDEE;CN=\"Doe, J\":mailto:J@x.org\r\n\
        BEGIN:VALARM\r\nTRIGGER:-PT5M\r\nEND:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    #[test]
    fn what_is_read_is_written_again() {
        let part = Part::read(ONE).unwrap();
        assert_eq!(part.write(), ONE);
        let event = part.events().next().unwrap();
        assert_eq!(event.text("SUMMARY"), "Two, three\nfour");
        let who = event.line("ATTENDEE").unwrap();
        assert_eq!(
            (who.param("CN"), who.who().as_str()),
            (Some("Doe, J"), "mailto:j@x.org")
        );
    }

    #[test]
    fn long_lines_are_folded_between_characters() {
        let mut part = Part::read(ONE).unwrap();
        part.set(Line::new("X-LONG", "ä".repeat(200)));
        let text = part.write();
        assert!(text.split("\r\n").all(|l| l.len() <= 75));
        assert_eq!(Part::read(&text).unwrap(), part);
    }

    #[test]
    fn broken_objects_are_refused() {
        for bad in [
            "",
            "BEGIN:VEVENT\nEND:VEVENT",
            "BEGIN:VCALENDAR\nEND:VEVENT",
            "END:X",
        ] {
            assert_eq!(Part::read(bad), None, "{bad}");
        }
    }
}
