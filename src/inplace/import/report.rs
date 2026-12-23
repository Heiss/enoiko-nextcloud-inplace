//! What one account's import did, for the operator and for `nc_imports`.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;

/// Lines printed per list; an account's stored report has all of them.
pub(super) const SHOWN: usize = 20;

#[derive(Default, Serialize)]
pub struct Report {
    pub folders: u64,
    pub files: u64,
    pub bytes: u64,
    /// Files and versions whose content was already stored by an earlier run.
    pub reused: u64,
    pub versions: u64,
    pub trashed: u64,
    pub favorites: u64,
    /// Tags on files and folders.
    pub tagged: u64,
    pub reminders: u64,
    /// Files the account locked by hand.
    pub locks: u64,
    /// Shares from other servers.
    pub received: u64,
    /// The account's own rules that tag files.
    pub tag_rules: u64,
    /// Photo albums.
    pub albums: u64,
    /// Comments on the account's files, by anybody.
    pub comments: u64,
    /// Entries of the activity stream.
    pub activities: u64,
    /// The picture the person chose came over.
    pub picture: bool,
    pub app_passwords: u64,
    /// Phones that go on getting push notifications.
    pub phones: u64,
    /// OAuth2 clients the account gave access.
    pub oauth_grants: u64,
    /// TOTP came over; the account is asked for its codes as before.
    pub second_factor: bool,
    pub calendars: u64,
    pub calendar_objects: u64,
    /// Calendars on other servers the account follows.
    pub subscriptions: u64,
    pub address_books: u64,
    pub contacts: u64,
    /// Data that should have come over and did not. Any entry keeps the
    /// account switched off.
    pub problems: Vec<String>,
    /// Data Enoiko has no place for yet, counted so nothing vanishes
    /// unnoticed; and differences worth knowing.
    pub notes: Vec<String>,
}

impl Report {
    pub fn problem(&mut self, what: impl Into<String>) {
        self.problems.push(what.into());
    }
    pub fn note(&mut self, what: impl Into<String>) {
        self.notes.push(what.into());
    }
    /// "12 file versions: not imported yet", and nothing for zero.
    pub fn left_behind(&mut self, n: i64, what: &str) {
        if n > 0 {
            self.note(format!("{n} {what}"));
        }
    }

    pub fn print(&self) {
        println!(
            "  {} files in {} folders ({} MiB, {} already stored), {} old versions, {} in the trash, {} favourites, {} tags, {} rules for tags, {} reminders, {} locks, {} albums, {} comments, {} activities",
            self.files,
            self.folders,
            self.bytes.div_ceil(1024 * 1024),
            self.reused,
            self.versions,
            self.trashed,
            self.favorites,
            self.tagged,
            self.tag_rules,
            self.reminders,
            self.locks,
            self.albums,
            self.comments,
            self.activities
        );
        println!(
            "  {} calendars with {} objects, {} calendar subscriptions, {} address books with {} contacts, {} app passwords, {} phones with push notifications, {} OAuth2 clients{}{}{}",
            self.calendars,
            self.calendar_objects,
            self.subscriptions,
            self.address_books,
            self.contacts,
            self.app_passwords,
            self.phones,
            self.oauth_grants,
            if self.second_factor {
                ", two-factor sign-in (TOTP)"
            } else {
                ""
            },
            if self.picture { ", a picture" } else { "" },
            match self.received {
                0 => String::new(),
                n => format!(", {n} shares from other servers"),
            }
        );
        list("note", &self.notes);
        list("PROBLEM", &self.problems);
    }
}

pub(super) fn list(label: &str, lines: &[String]) {
    for l in lines.iter().take(SHOWN) {
        println!("  {label}: {l}");
    }
    if lines.len() > SHOWN {
        println!(
            "  {label}: … and {} more (enoiko nextcloud status --user <uid>)",
            lines.len() - SHOWN
        );
    }
}

/// Tells the operator now and then how far the contents of an account are:
/// a large one takes hours.
pub struct Progress {
    files: usize,
    bytes: u64,
    began: Instant,
    state: Mutex<Passed>,
}

struct Passed {
    files: usize,
    bytes: u64,
    told: Instant,
}

impl Progress {
    const EVERY: Duration = Duration::from_secs(30);

    pub fn new(sizes: impl Iterator<Item = i64>) -> Self {
        let (files, bytes) = sizes.fold((0, 0), |(n, sum), s| (n + 1, sum + size(s)));
        let now = Instant::now();
        Self {
            files,
            bytes,
            began: now,
            state: Mutex::new(Passed {
                files: 0,
                bytes: 0,
                told: now,
            }),
        }
    }

    /// One more file is dealt with.
    pub fn step(&self, bytes: i64) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.files += 1;
        s.bytes += size(bytes);
        if s.told.elapsed() >= Self::EVERY {
            s.told = Instant::now();
            println!("  {}", self.line(&s, self.began.elapsed()));
        }
    }

    fn line(&self, s: &Passed, passed: Duration) -> String {
        format!(
            "{} of {} files and versions, {} of {} MiB, after {}:{:02} min",
            s.files,
            self.files,
            s.bytes >> 20,
            self.bytes >> 20,
            passed.as_secs() / 60,
            passed.as_secs() % 60
        )
    }
}

/// Nextcloud's -1 is "not known yet".
fn size(bytes: i64) -> u64 {
    bytes.max(0) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_adds_up_and_takes_unknown_sizes() {
        let p = Progress::new([3 << 20, -1, 1 << 20].into_iter());
        p.step(3 << 20);
        p.step(-1);
        assert_eq!(
            p.line(&p.state.lock().unwrap(), Duration::from_secs(150)),
            "2 of 3 files and versions, 3 of 4 MiB, after 2:30 min"
        );
    }
}
