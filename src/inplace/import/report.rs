//! What one account's import did, for the operator and for `nc_imports`.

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
    /// Photo albums.
    pub albums: u64,
    /// Comments on the account's files, by anybody.
    pub comments: u64,
    /// Entries of the activity stream.
    pub activities: u64,
    pub app_passwords: u64,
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
            "  {} files in {} folders ({} MiB, {} already stored), {} old versions, {} in the trash, {} favourites, {} tags, {} reminders, {} albums, {} comments, {} activities",
            self.files,
            self.folders,
            self.bytes.div_ceil(1024 * 1024),
            self.reused,
            self.versions,
            self.trashed,
            self.favorites,
            self.tagged,
            self.reminders,
            self.albums,
            self.comments,
            self.activities
        );
        println!(
            "  {} calendars with {} objects, {} calendar subscriptions, {} address books with {} contacts, {} app passwords, {} OAuth2 clients{}",
            self.calendars,
            self.calendar_objects,
            self.subscriptions,
            self.address_books,
            self.contacts,
            self.app_passwords,
            self.oauth_grants,
            if self.second_factor {
                ", two-factor sign-in (TOTP)"
            } else {
                ""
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
