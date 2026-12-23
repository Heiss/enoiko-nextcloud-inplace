//! The last step: what connects accounts. Groups, shares, public links,
//! shared calendars and address books.
//!
//! Repeatable: every item is recorded in `inplace.nc_import_shared` and not
//! touched again, so what users change or delete in Enoiko stays that way,
//! and a later run only adds what waited for an account to arrive.
//!
//! Decision: `inplace/docs/decisions/importer-shares-last.md`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use chrono::{DateTime, Utc};
use uuid::Uuid;

use super::account;
use super::activity;
use super::admin_settings;
use super::albums::{self, Collaborator, Photo};
use super::comments;
use super::favorites;
use super::flow;
use super::locks;
use super::pim;
use super::reminders;
use super::report::{SHOWN, list};
use super::source::{Arg, Rec, Source, timestamp};
use super::target::Target;
use crate::application::ports::authorization_ports::AuthorizationEngine;
use crate::application::ports::share_ports::ShareStoragePort;
use crate::domain::entities::share::{Share, ShareItemType};
use crate::domain::entities::subject_group::{GroupMember, SubjectGroup};
use crate::domain::repositories::subject_group_repository::SubjectGroupRepository;
use crate::domain::services::authorization::{Permission, Resource, Role, Subject};
use crate::inplace::dav::calendar_settings;
use crate::inplace::dav::public_calendars;
use crate::inplace::dav::shared as collections;
use crate::inplace::dav::systemtags::Object;
use crate::inplace::federation::outgoing;
use crate::inplace::federation::reshare::{self as passed_on, PassedOn};
use crate::inplace::link_rights;
use crate::inplace::share_attributes::{self, Stored};
use crate::inplace::share_mail::{self, Sent};
use crate::inplace::share_notes;
use crate::inplace::share_numbers;
use crate::inplace::shares::{Meta, asks_for_files, role_for, write_meta};
use crate::inplace::{grant_rights, reshare};

/// Nextcloud's share types (`OCP\Share\IShare`).
mod kind {
    pub const USER: i64 = 0;
    pub const GROUP: i64 = 1;
    /// One member's own state of a group share.
    pub const USER_OF_GROUP: i64 = 2;
    pub const LINK: i64 = 3;
    pub const EMAIL: i64 = 4;
    /// An account on another server.
    pub const REMOTE: i64 = 6;
}

/// Nextcloud's permission bits.
const READ: i64 = 1;
const CREATE: i64 = 4;
const DELETE: i64 = 8;
const SHARE: i64 = 16;

/// `oc_share.accepted`: the recipient declined.
const REJECTED: i64 = 2;

/// Room for the shares Nextcloud still makes while accounts move.
const NUMBER_GAP: i64 = 1_000_000;

/// Nextcloud's administrators; a role in Enoiko, not a group.
const ADMIN_GROUP: &str = "admin";

#[derive(Default)]
struct Shared {
    groups: u64,
    members: u64,
    shares: u64,
    links: u64,
    remote: u64,
    calendars: u64,
    address_books: u64,
    reminders: u64,
    favorites: u64,
    locks: u64,
    tag_rules: u64,
    photos: u64,
    albums: u64,
    activities: u64,
    already: u64,
    /// Nextcloud accounts something still waits for, and how much.
    waiting: BTreeMap<String, u64>,
    /// What does not come over, by reason.
    left: BTreeMap<&'static str, u64>,
    notes: Vec<String>,
    problems: Vec<String>,
}

impl Shared {
    fn leave(&mut self, why: &'static str) {
        *self.left.entry(why).or_default() += 1;
    }

    fn print(&self) {
        println!(
            "{} groups with {} members, {} shares, {} public links, \
             {} shares with other servers, {} shared calendars, \
             {} shared address books, {} file reminders, {} favourites, {} file locks, {} rules for tags, \
             {} photos in albums, {} album shares, {} activities ({} imported earlier)",
            self.groups,
            self.members,
            self.shares,
            self.links,
            self.remote,
            self.calendars,
            self.address_books,
            self.reminders,
            self.favorites,
            self.locks,
            self.tag_rules,
            self.photos,
            self.albums,
            self.activities,
            self.already
        );
        let notes: Vec<String> = self
            .left
            .iter()
            .map(|(why, n)| format!("{n} {why}"))
            .chain(self.notes.iter().cloned())
            .collect();
        list("note", &notes);
        if !self.waiting.is_empty() {
            let names: Vec<&str> = self
                .waiting
                .keys()
                .map(String::as_str)
                .take(SHOWN)
                .collect();
            println!(
                "  waiting for accounts that are not imported yet: {} ({}{}); run this again after them",
                self.waiting.values().sum::<u64>(),
                names.join(", "),
                if self.waiting.len() > SHOWN {
                    ", …"
                } else {
                    ""
                }
            );
        }
        list("PROBLEM", &self.problems);
    }
}

/// Keep the numbers Enoiko gives shares above all of Nextcloud's. From the
/// first account on: it may share before the shares come over. What was
/// shared here before keeps its number, which other servers may know.
pub async fn reserve_numbers(src: &Source, dst: &Target) -> Result<(), String> {
    let highest = src
        .rows("SELECT int(MAX(id)) AS n FROM {share}", &[])
        .await?
        .first()
        .map_or(0, |r| r.int("n"));
    dst.reserve_ids("inplace.nc_share_ids", "id", highest, NUMBER_GAP, &[])
        .await
}

/// Why one item is not imported now.
enum Skip {
    /// The account it needs is not imported yet.
    Waiting(String),
    Never(&'static str),
    Problem(String),
}

impl From<String> for Skip {
    fn from(e: String) -> Self {
        Skip::Problem(e)
    }
}

/// Imported accounts by Nextcloud uid, and every uid Nextcloud has.
struct People {
    here: HashMap<String, Uuid>,
    all: HashSet<String>,
}

impl People {
    fn sorted(&self) -> Vec<(String, Uuid)> {
        let mut here: Vec<_> = self.here.iter().map(|(u, id)| (u.clone(), *id)).collect();
        here.sort();
        here
    }

    fn find(&self, uid: &str) -> Result<Uuid, Skip> {
        match self.here.get(uid) {
            Some(id) => Ok(*id),
            None if self.all.contains(uid) => Err(Skip::Waiting(uid.to_owned())),
            None => Err(Skip::Never("belong to accounts Nextcloud no longer has")),
        }
    }
}

struct Run<'a> {
    src: &'a Source,
    dst: &'a Target,
    people: People,
    /// `None`: deleted in Enoiko after it was imported.
    groups: HashMap<String, Option<Uuid>>,
    done: HashSet<(String, String)>,
    out: Shared,
}

/// Exit code: 1 when something that should have come over did not.
pub async fn import(src: &Source, dst: &Target) -> Result<u8, String> {
    let here = account::here(dst).await?;
    if here.is_empty() {
        return Err("no account is imported yet; shares come last".into());
    }
    let groups = sqlx::query_as::<_, (String, Option<Uuid>)>(
        "SELECT gid, group_id FROM inplace.nc_import_groups",
    )
    .fetch_all(dst.pool.as_ref())
    .await
    .map_err(db)?;
    let done =
        sqlx::query_as::<_, (String, String)>("SELECT kind, nc_id FROM inplace.nc_import_shared")
            .fetch_all(dst.pool.as_ref())
            .await
            .map_err(db)?;
    let mut run = Run {
        src,
        dst,
        people: People {
            here,
            all: account::uids(src).await?.into_iter().collect(),
        },
        groups: groups.into_iter().collect(),
        done: done.into_iter().collect(),
        out: Shared::default(),
    };
    run.groups().await?;
    run.tag_groups().await?;
    run.files().await?;
    run.dav().await?;
    run.own_names().await?;
    run.reminders().await?;
    run.favorites().await?;
    run.locks().await?;
    run.tag_rules().await?;
    run.albums().await?;
    run.activities().await?;
    run.out.print();
    Ok(u8::from(!run.out.problems.is_empty()))
}

impl Run<'_> {
    fn is_done(&mut self, kind: &str, id: &str) -> bool {
        let done = self.done.contains(&(kind.to_owned(), id.to_owned()));
        self.out.already += u64::from(done);
        done
    }

    /// Remember an item as imported. The row goes with either account, and
    /// with the one that owns the file, folder or calendar `item`: when any of
    /// them is imported again, so is this.
    async fn record(
        &self,
        kind: &str,
        id: &str,
        owner: Uuid,
        recipient: Option<Uuid>,
        item: Option<Uuid>,
    ) -> Result<(), String> {
        sqlx::query(
            "INSERT INTO inplace.nc_import_shared
                    (kind, nc_id, owner_id, recipient_id, item_owner_id)
             VALUES ($1, $2, $3, $4, COALESCE(
                 (SELECT d.default_for_user FROM storage.files f
                    JOIN storage.drives d ON d.id = f.drive_id WHERE f.id = $5),
                 (SELECT d.default_for_user FROM storage.folders f
                    JOIN storage.drives d ON d.id = f.drive_id WHERE f.id = $5),
                 (SELECT c.owner_id FROM caldav.calendars c WHERE c.id = $5)))
             ON CONFLICT DO NOTHING",
        )
        .bind(kind)
        .bind(id)
        .bind(owner)
        .bind(recipient)
        .bind(item)
        .execute(self.dst.pool.as_ref())
        .await
        .map_err(db)?;
        Ok(())
    }

    /// Count the outcome of one item; only a broken database ends the run.
    fn settle(&mut self, what: &str, r: Result<(), Skip>, count: fn(&mut Shared) -> &mut u64) {
        match r {
            Ok(()) => *count(&mut self.out) += 1,
            Err(Skip::Waiting(uid)) => *self.out.waiting.entry(uid).or_default() += 1,
            Err(Skip::Never(why)) => self.out.leave(why),
            Err(Skip::Problem(e)) => self.out.problems.push(format!("{what}: {e}")),
        }
    }

    // ── groups ──────────────────────────────────────────────────────────

    async fn groups(&mut self) -> Result<(), String> {
        let rows = self
            .src
            .rows("SELECT gid, displayname FROM {groups} ORDER BY gid", &[])
            .await?;
        let shared_with: BTreeSet<String> = self
            .src
            .rows("SELECT share_with FROM {share} WHERE share_type = 1", &[])
            .await?
            .iter()
            .map(|r| r.text("share_with"))
            .collect();
        let listed = admin_settings::listed_groups(&self.dst.pool).await?;
        let admin = shared_with.contains(ADMIN_GROUP) || listed.contains(ADMIN_GROUP);
        for r in rows {
            let gid = r.text("gid");
            if self.groups.contains_key(&gid) || (gid == ADMIN_GROUP && !admin) {
                continue;
            }
            let made = self.group(&gid, r.opt("displayname")).await;
            self.settle(&format!("group '{gid}'"), made, |o| &mut o.groups);
        }
        let members = self
            .src
            .rows("SELECT gid, uid FROM {group_user} ORDER BY gid, uid", &[])
            .await?;
        for m in members {
            let (gid, uid) = (m.text("gid"), m.text("uid"));
            let Some(Some(group)) = self.groups.get(&gid).copied() else {
                continue;
            };
            // Neither part contains a line break.
            let key = format!("{gid}\n{uid}");
            if self.is_done("member", &key) {
                continue;
            }
            let joined = match self.people.find(&uid) {
                Ok(user) => self.join(group, user, &key).await.map_err(Skip::from),
                Err(s) => Err(s),
            };
            self.settle(&format!("member '{uid}' of group '{gid}'"), joined, |o| {
                &mut o.members
            });
        }
        Ok(())
    }

    /// The groups that may assign a restricted tag, once per tag: what an
    /// administrator changes in Enoiko afterwards stays.
    async fn tag_groups(&mut self) -> Result<(), String> {
        let open: HashMap<i64, i64> = sqlx::query_as(
            "SELECT nc_id, tag_id FROM inplace.nc_import_tags
              WHERE tag_id IS NOT NULL AND NOT groups_done",
        )
        .fetch_all(self.dst.pool.as_ref())
        .await
        .map_err(db)?
        .into_iter()
        .collect();
        if open.is_empty() {
            return Ok(());
        }
        let rows = self
            .src
            .rows(
                "SELECT int(systemtagid) AS tag, gid FROM {systemtag_group}",
                &[],
            )
            .await?;
        let (mut tags, mut groups) = (Vec::new(), Vec::new());
        for r in rows {
            // By number: Enoiko's group can have another name.
            if let (Some(tag), Some(Some(group))) =
                (open.get(&r.int("tag")), self.groups.get(&r.text("gid")))
            {
                tags.push(*tag);
                groups.push(*group);
            }
        }
        let mut tx = self.dst.pool.begin().await.map_err(db)?;
        sqlx::query(
            "INSERT INTO inplace.nc_systemtag_groups (tag_id, group_name)
             SELECT i.tag, g.name::text
               FROM UNNEST($1::bigint[], $2::uuid[]) AS i (tag, group_id)
               JOIN auth.subject_groups g ON g.id = i.group_id
             ON CONFLICT DO NOTHING",
        )
        .bind(&tags)
        .bind(&groups)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        sqlx::query("UPDATE inplace.nc_import_tags SET groups_done = true WHERE nc_id = ANY($1)")
            .bind(open.keys().copied().collect::<Vec<_>>())
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        tx.commit().await.map_err(db)
    }

    async fn group(&mut self, gid: &str, display_name: Option<String>) -> Result<(), Skip> {
        let shown = display_name.unwrap_or_else(|| gid.to_owned());
        let name = self.free_group_name(gid).await?;
        let description = (shown != name).then_some(shown);
        let group = SubjectGroup::new(&name, description).map_err(|e| e.to_string())?;
        let group = self
            .dst
            .groups
            .create(&group)
            .await
            .map_err(|e| e.to_string())?;
        if name != gid {
            admin_settings::rename_group(&self.dst.pool, gid, &name).await?;
        }
        sqlx::query("INSERT INTO inplace.nc_import_groups (gid, group_id) VALUES ($1, $2)")
            .bind(gid)
            .bind(group.id)
            .execute(self.dst.pool.as_ref())
            .await
            .map_err(db)?;
        self.groups.insert(gid.to_owned(), Some(group.id));
        Ok(())
    }

    /// Never an existing group: its members would get what was shared with
    /// Nextcloud's group of that name.
    async fn free_group_name(&self, gid: &str) -> Result<String, String> {
        let base = group_name(gid);
        let mut name = base.clone();
        let mut n = 2;
        while self
            .dst
            .groups
            .get_by_name(&name)
            .await
            .map_err(|e| e.to_string())?
            .is_some()
        {
            name = format!("{base}-{n}");
            n += 1;
        }
        Ok(name)
    }

    async fn join(&self, group: Uuid, user: Uuid, key: &str) -> Result<(), String> {
        self.dst
            .groups
            .add_member(group, GroupMember::User(user), user)
            .await
            .map_err(|e| e.to_string())?;
        self.record("member", key, user, None, None).await
    }

    fn group_subject(&self, gid: &str) -> Result<Subject, Skip> {
        match self.groups.get(gid) {
            Some(Some(id)) => Ok(Subject::Group(*id)),
            Some(None) => Err(Skip::Never("are for groups deleted in Enoiko")),
            None => Err(Skip::Never("are for groups Nextcloud no longer has")),
        }
    }

    // ── files and folders ───────────────────────────────────────────────

    async fn files(&mut self) -> Result<(), String> {
        let limits: HashMap<String, (i64, i64)> = if self.src.has_table("shares_limits").await? {
            self.src
                .rows(
                    "SELECT id, int(\"limit\") AS max, int(downloads) AS used FROM {shares_limits}",
                    &[],
                )
                .await?
                .iter()
                .map(|r| (r.text("id"), (r.int("max"), r.int("used"))))
                .collect()
        } else {
            HashMap::new()
        };
        // Shares passed on between three servers, with the number each has at
        // the other server that takes part.
        let numbers: HashMap<i64, String> = if self.src.has_table("federated_reshares").await? {
            self.src
                .rows(
                    "SELECT int(share_id) AS id, text(remote_id) AS number FROM {federated_reshares}",
                    &[],
                )
                .await?
                .iter()
                .map(|r| (r.int("id"), r.text("number")))
                .collect()
        } else {
            HashMap::new()
        };
        let rows = self
            .src
            .rows(
                "SELECT int(id) AS id, int(share_type) AS share_type, share_with, password, \
                        uid_owner, uid_initiator, int(file_source) AS file_source, file_target, \
                        int(permissions) AS permissions, int(stime) AS stime, \
                        int(accepted) AS accepted, when(expiration) AS expiration, token, \
                        int(hide_download) AS hide_download, label, text(note) AS note, \
                        text(attributes) AS attributes \
                 FROM {share} WHERE item_type IN ('file', 'folder') ORDER BY id",
                &[],
            )
            .await?;
        for r in rows {
            let id = r.int("id").to_string();
            let share_type = r.int("share_type");
            if share_type == kind::USER_OF_GROUP {
                if self.done.contains(&("share".to_owned(), id.clone())) {
                    continue;
                }
                if let Err(Skip::Problem(e)) = self.member_place(&r, &id).await {
                    self.out.problems.push(format!("group share {id}: {e}"));
                }
                continue;
            }
            if self.is_done("share", &id) {
                continue;
            }
            let what = format!(
                "share {id} by '{}' ({})",
                r.text("uid_owner"),
                r.text("file_target")
            );
            match share_type {
                kind::USER | kind::GROUP => {
                    let made = self.grant(&r, &id).await;
                    self.settle(&what, made, |o| &mut o.shares);
                }
                kind::LINK | kind::EMAIL => {
                    let limit = limits.get(&r.text("token")).copied();
                    let made = self.link(&r, &id, limit, None).await;
                    self.settle(&what, made, |o| &mut o.links);
                }
                kind::REMOTE => {
                    let number = numbers.get(&r.int("id")).map(String::as_str);
                    let made = if self.people.all.contains(&r.text("uid_owner")) {
                        self.link(&r, &id, None, number).await
                    } else {
                        self.pass_on(&r, &id, number).await
                    };
                    self.settle(&what, made, |o| &mut o.remote);
                }
                _ => self
                    .out
                    .leave("shares with teams, chats or groups on other servers: Enoiko has none"),
            }
        }
        Ok(())
    }

    /// What user shares and links have in common: who made it, what it is
    /// for, and until when.
    async fn common(&self, r: &Rec) -> Result<(Uuid, Resource, Option<DateTime<Utc>>), Skip> {
        let owner = r.text("uid_owner");
        self.people.find(&owner)?;
        // Someone who passed a share on manages what they passed on.
        // Somebody on another server who did has no account here.
        let by = r
            .opt("uid_initiator")
            .filter(|by| r.int("share_type") != kind::REMOTE || self.people.all.contains(by));
        let by = self.people.find(&by.unwrap_or(owner))?;
        let expires = r.opt("expiration").map(|t| timestamp(&t)).transpose()?;
        if expires.is_some_and(|t| t <= Utc::now()) {
            return Err(Skip::Never("shares had expired"));
        }
        let between_people = matches!(
            r.int("share_type"),
            kind::USER | kind::GROUP | kind::USER_OF_GROUP
        );
        if !between_people && download_forbidden(&r.text("attributes")) {
            return Err(Skip::Never(
                "links allow looking but not downloading, which Enoiko's page for them cannot; \
                 not imported",
            ));
        }
        let item: Option<(String, Uuid)> = sqlx::query_as(
            "SELECT o.object_type, o.object_id FROM storage.nextcloud_object_ids o
              WHERE o.id = $1
                AND (EXISTS (SELECT 1 FROM storage.files f WHERE f.id = o.object_id AND NOT f.is_trashed)
                  OR EXISTS (SELECT 1 FROM storage.folders d WHERE d.id = o.object_id AND NOT d.is_trashed))",
        )
        .bind(r.int("file_source"))
        .fetch_optional(self.dst.pool.as_ref())
        .await
        .map_err(db)?;
        let resource = match item {
            Some((t, id)) if t == "folder" => Resource::Folder(id),
            Some((_, id)) => Resource::File(id),
            None => return Err(Skip::Never("shares are for files that are not in Enoiko")),
        };
        Ok((by, resource, expires))
    }

    async fn grant(&mut self, r: &Rec, id: &str) -> Result<(), Skip> {
        let (by, resource, expires) = self.common(r).await?;
        let with = r.text("share_with");
        let (subject, recipient) = if r.int("share_type") == kind::GROUP {
            (self.group_subject(&with)?, None)
        } else {
            if r.int("accepted") == REJECTED {
                return Err(Skip::Never("shares were declined by their recipient"));
            }
            let user = self.people.find(&with)?;
            (Subject::User(user), Some(user))
        };
        let bits = r.int("permissions");
        if bits & READ == 0 {
            return Err(Skip::Never(
                "shares do not let the recipient read; not imported",
            ));
        }
        let bits = grant_rights::on_item(bits, matches!(resource, Resource::Folder(_)));
        let grant = self
            .set(by, subject, role_for(bits).into(), bits, resource, expires)
            .await?;
        if let Some(grant) = grant {
            self.keep_number(grant, r).await?;
            if let Some(attributes) = r.opt("attributes") {
                self.keep_attributes(grant, r, &attributes).await?;
            }
            grant_rights::write(&self.dst.pool, grant, bits)
                .await
                .map_err(|e| e.to_string())?;
            share_notes::write(&self.dst.pool, grant, &r.text("note"))
                .await
                .map_err(db)?;
            if bits & SHARE != 0 {
                reshare::allow(&self.dst.pool, grant, true)
                    .await
                    .map_err(|e| e.to_string())?;
            }
        }
        if let Some(user) = recipient {
            self.place(user, resource, r.opt("file_target")).await?;
        }
        self.record("share", id, by, recipient, Some(resource.id()))
            .await?;
        Ok(())
    }

    /// What Nextcloud keeps with a share, such as that it is for looking
    /// only.
    async fn keep_attributes(&self, share: Uuid, r: &Rec, attributes: &str) -> Result<(), String> {
        let list = share_attributes::parse(Some(&as_the_api_says(attributes)))?;
        let stored = Stored {
            attributes: list.unwrap_or_default(),
            hide_download: r.int("hide_download") != 0,
        };
        share_attributes::save(&self.dst.pool, share, &stored)
            .await
            .map_err(|e| e.to_string())
    }

    /// Clients name a share by its number, which stays.
    async fn keep_number(&self, share: Uuid, r: &Rec) -> Result<(), String> {
        share_numbers::adopt(&self.dst.pool, share, r.int("id"))
            .await
            .map_err(db)
    }

    /// Where one member has a group share. The share itself is reported with
    /// the group's row, so only a failure is worth a word here.
    async fn member_place(&self, r: &Rec, id: &str) -> Result<(), Skip> {
        let (by, resource, _) = self.common(r).await?;
        let user = self.people.find(&r.text("share_with"))?;
        let target = r.opt("file_target").filter(|_| r.int("permissions") != 0);
        self.place(user, resource, target).await?;
        self.record("share", id, by, Some(user), Some(resource.id()))
            .await?;
        Ok(())
    }

    /// Remember the item's place in the recipient's own tree; `None` when
    /// they removed it. Of two shares of one item the visible one counts.
    async fn place(
        &self,
        user: Uuid,
        resource: Resource,
        target: Option<String>,
    ) -> Result<(), String> {
        sqlx::query(
            "INSERT INTO inplace.nc_share_targets AS t
                    (recipient_id, resource_type, resource_id, target)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (recipient_id, resource_type, resource_id)
             DO UPDATE SET target = EXCLUDED.target, updated_at = now()
              WHERE t.target IS NULL",
        )
        .bind(user)
        .bind(resource.type_str())
        .bind(resource.id())
        .bind(target)
        .execute(self.dst.pool.as_ref())
        .await
        .map_err(db)?;
        Ok(())
    }

    /// Grant a role unless that would take something away or, by mixing two
    /// shares of the same item, allow more than either did. The grant's id if
    /// it was made or renewed.
    async fn set(
        &mut self,
        by: Uuid,
        subject: Subject,
        role: Role,
        bits: i64,
        resource: Resource,
        expires: Option<DateTime<Utc>>,
    ) -> Result<Option<Uuid>, String> {
        let held: Option<(i32, Option<DateTime<Utc>>)> = sqlx::query_as(
            "SELECT COALESCE(n.bits, inplace.nc_role_bits(g.role)), g.expires_at
               FROM storage.role_grants g
               LEFT JOIN inplace.nc_grant_rights n ON n.grant_id = g.id
              WHERE subject_type = $1 AND subject_id = $2 AND resource_type = $3 AND resource_id = $4",
        )
        .bind(subject.type_str())
        .bind(subject.id())
        .bind(resource.type_str())
        .bind(resource.id())
        .fetch_optional(self.dst.pool.as_ref())
        .await
        .map_err(db)?;
        if let Some((held, until)) = held {
            let held = i64::from(held);
            let covers = |a: i64, b: i64| b & !SHARE & !a == 0;
            let outlasts = |a: Option<DateTime<Utc>>, b: Option<DateTime<Utc>>| match (a, b) {
                (None, _) => true,
                (Some(_), None) => false,
                (Some(a), Some(b)) => a >= b,
            };
            if !(covers(bits, held) && outlasts(expires, until)) {
                if !(covers(held, bits) && outlasts(until, expires)) {
                    self.out.leave(
                        "items were shared twice with the same recipient on different terms; \
                         the first share counts",
                    );
                }
                return Ok(None);
            }
        }
        self.dst
            .authz
            .set_role(by, subject, role, resource, expires)
            .await
            .map(|g| Some(g.id))
            .map_err(|e| e.to_string())
    }

    /// A share from another server that somebody here passed on to a third.
    /// The owner's server has it; here is only what lets them take it back.
    async fn pass_on(&mut self, r: &Rec, id: &str, number: Option<&str>) -> Result<(), Skip> {
        const GONE: Skip =
            Skip::Never("shares of other servers' files that were passed on are gone");
        let uid = r.text("uid_initiator");
        let user = self.people.find(&uid)?;
        // Only the whole share can be passed on, so the file is its root.
        let mounts = self
            .src
            .rows(
                "SELECT mount_point FROM {mounts} WHERE user_id = ? AND int(root_id) = ?",
                &[Arg::S(&uid), Arg::I(r.int("file_source"))],
            )
            .await?;
        let mount = mounts.first().map(|m| m.text("mount_point"));
        let place = mount
            .as_deref()
            .and_then(|m| m.strip_prefix(&format!("/{uid}/files")))
            .map(|m| m.trim_end_matches('/'));
        let (Some(place), Some(number)) = (place, number) else {
            return Err(GONE);
        };
        let received = self
            .src
            .rows(
                "SELECT refresh_token AS secret FROM {share_external} \
                 WHERE \"user\" = ? AND mountpoint = ? AND accepted = 1",
                &[Arg::S(&uid), Arg::S(place)],
            )
            .await?;
        let Some(secret) = received.first().and_then(|e| e.opt("secret")) else {
            return Err(GONE);
        };
        let kept = PassedOn {
            received: &secret,
            share_with: &r.text("share_with"),
            token: &r.text("token"),
            provider_id: number,
            sender_id: id,
            permissions: r.int("permissions"),
            created_at: DateTime::from_timestamp(r.int("stime"), 0).unwrap_or_default(),
        };
        let Some(share) = passed_on::adopt(&self.dst.pool, user, &kept)
            .await
            .map_err(db)?
        else {
            return Err(GONE);
        };
        self.keep_number(share, r).await?;
        self.record("share", id, user, None, None).await?;
        Ok(())
    }

    /// A public link under the address it had. `number`: what the server
    /// that asked for it calls a share with another server.
    async fn link(
        &mut self,
        r: &Rec,
        id: &str,
        limit: Option<(i64, i64)>,
        number: Option<&str>,
    ) -> Result<(), Skip> {
        let (by, resource, expires) = self.common(r).await?;
        let is_folder = matches!(resource, Resource::Folder(_));
        let Some(bits) = link_bits(r.int("permissions"), is_folder) else {
            return Err(Skip::Never("links allow nothing"));
        };
        let password = match r.opt("password") {
            None => None,
            Some(h) => match account::argon2_phc(&h) {
                Some(phc) => Some(phc.to_owned()),
                None => {
                    return Err(Skip::Never(
                        "links have a password hash too old to take over; share them again",
                    ));
                }
            },
        };
        let token = r.text("token");
        let (kind, item) = match resource {
            Resource::Folder(id) => (ShareItemType::Folder, id),
            r => (ShareItemType::File, r.id()),
        };
        // An interrupted run may have left the link without its grant.
        let known: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM storage.shares WHERE token = $1")
                .bind(&token)
                .fetch_optional(self.dst.pool.as_ref())
                .await
                .map_err(db)?;
        // Nextcloud writes no path for a share by mail.
        let mut name = r.text("file_target").trim_start_matches('/').to_owned();
        if name.is_empty() {
            name = sqlx::query_scalar(
                "SELECT name FROM storage.files WHERE id = $1
                 UNION ALL SELECT name FROM storage.folders WHERE id = $1",
            )
            .bind(item)
            .fetch_optional(self.dst.pool.as_ref())
            .await
            .map_err(db)?
            .unwrap_or_default();
        }
        let share = Share::from_raw(
            known.unwrap_or_else(Uuid::new_v4),
            item.to_string(),
            Some(name),
            kind,
            token,
            password,
            None,
            r.int("stime").max(0) as u64,
            by,
            0,
            limit.map(|(max, _)| u32::try_from(max).unwrap_or(u32::MAX)),
            limit.map_or(0, |(_, used)| used.max(0) as u64),
        );
        let share = self
            .dst
            .links
            .save_share(&share)
            .await
            .map_err(|e| e.to_string())?;
        let meta = Meta {
            label: r.opt("label").unwrap_or_default(),
            note: r.text("note"),
            hide_download: r.int("hide_download") != 0,
            file_request: asks_for_files(&as_the_api_says(&r.text("attributes")))
                .unwrap_or_default(),
        };
        self.keep_number(share.id(), r).await?;
        write_meta(&self.dst.pool, share.id(), &meta)
            .await
            .map_err(db)?;
        // A link sent by mail stays a share by mail, to the same addresses.
        if r.int("share_type") == kind::EMAIL {
            // Empty for a file request, whose recipients are attributes.
            let to = r.text("share_with");
            let sent = Sent::read(&to, Some(&as_the_api_says(&r.text("attributes"))));
            let pool = &self.dst.pool;
            match sent {
                Some(sent) => share_mail::write_all(pool, share.id(), &sent).await,
                // One Enoiko would not send to; it was sent long ago.
                None => share_mail::write(pool, share.id(), &to).await,
            }
            .map_err(db)?;
        }
        // To another server a share is a link, too: its token is the secret
        // that server mounts it with.
        if r.int("share_type") == kind::REMOTE {
            let accepted = r.int("accepted") == 1;
            let asker = r.text("uid_initiator");
            outgoing::adopt(
                &self.dst.pool,
                share.id(),
                &r.text("share_with"),
                id,
                accepted,
                number.map(|n| (asker.as_str(), n)),
            )
            .await
            .map_err(db)?;
        }
        // One that only takes uploads never has a grant on the folder, not even
        // between these two steps: the server may be running.
        let opens = if bits & READ != 0 {
            resource
        } else {
            Resource::Folder(share.id())
        };
        self.dst
            .authz
            .set_role(by, Subject::Token(share.id()), Role::Viewer, opens, expires)
            .await
            .map_err(|e| e.to_string())?;
        if bits != link_rights::READ_ONLY {
            link_rights::write(&self.dst.pool, share.id(), bits)
                .await
                .map_err(|e| e.to_string())?;
        }
        self.record("share", id, by, None, Some(resource.id()))
            .await?;
        Ok(())
    }

    // ── calendars and address books ─────────────────────────────────────

    async fn dav(&mut self) -> Result<(), String> {
        let rows = self
            .src
            .rows(
                "SELECT int(s.id) AS id, s.principaluri AS with_principal, s.type, \
                        int(s.access) AS access, s.publicuri AS token, \
                        COALESCE(c.uri, b.uri) AS uri, \
                        COALESCE(c.principaluri, b.principaluri) AS owner \
                 FROM {dav_shares} s \
                 LEFT JOIN {calendars} c ON s.type = 'calendar' AND c.id = s.resourceid \
                 LEFT JOIN {addressbooks} b ON s.type = 'addressbook' AND b.id = s.resourceid \
                 ORDER BY s.id",
                &[],
            )
            .await?;
        for r in rows {
            let id = r.int("id").to_string();
            if self.is_done("dav", &id) {
                continue;
            }
            let what = format!("shared {} '{}'", r.text("type"), r.text("uri"));
            let made = self.dav_share(&r, &id).await;
            if r.text("type") == "calendar" {
                self.settle(&what, made, |o| &mut o.calendars);
            } else {
                self.settle(&what, made, |o| &mut o.address_books);
            }
        }
        Ok(())
    }

    async fn dav_share(&mut self, r: &Rec, id: &str) -> Result<(), Skip> {
        // OCA\DAV\DAV\Sharing\Backend: 2 read-write, 3 read, 4 public link,
        // 5 declined.
        let role = match r.int("access") {
            2 => Role::Editor,
            // A published calendar has no role to give; see below.
            3 | 4 => Role::Viewer,
            _ => return self.declined(r, id).await,
        };
        let gone = Skip::Never("shares are for calendars or address books that no longer exist");
        let owner = r.text("owner");
        let Some(owner) = owner.strip_prefix("principals/users/") else {
            return Err(gone);
        };
        let by = self.people.find(owner)?;
        let sql = if r.text("type") == "calendar" {
            "SELECT calendar_id FROM inplace.nc_calendars WHERE owner_id = $1 AND uri = $2"
        } else {
            "SELECT address_book_id FROM inplace.nc_address_books WHERE owner_id = $1 AND uri = $2"
        };
        let Some(item) = sqlx::query_scalar::<_, Uuid>(sql)
            .bind(by)
            .bind(r.text("uri"))
            .fetch_optional(self.dst.pool.as_ref())
            .await
            .map_err(db)?
        else {
            return Err(gone);
        };
        let resource = if r.text("type") == "calendar" {
            Resource::Calendar(item)
        } else {
            Resource::AddressBook(item)
        };
        if r.int("access") == 4 {
            let (Resource::Calendar(_), Some(token)) = (resource, r.opt("token")) else {
                return Err(gone);
            };
            public_calendars::store(&self.dst.pool, item, &token)
                .await
                .map_err(db)?;
            self.record("dav", id, by, None, None).await?;
            return Ok(());
        }
        let with = r.text("with_principal");
        let (subject, recipient) = if let Some(uid) = with.strip_prefix("principals/users/") {
            let user = self.people.find(uid)?;
            (Subject::User(user), Some(user))
        } else if let Some(gid) = with.strip_prefix("principals/groups/") {
            // Group principals are URL-encoded there; user principals are not.
            let gid = urlencoding::decode(gid).map_or(gid.into(), |g| g.into_owned());
            (self.group_subject(&gid)?, None)
        } else {
            return Err(Skip::Never(
                "shares with other servers, teams or chats: Enoiko has none",
            ));
        };
        self.set(
            by,
            subject,
            role,
            grant_rights::of_role(role),
            resource,
            None,
        )
        .await?;
        self.record("dav", id, by, recipient, None).await?;
        Ok(())
    }

    /// Someone took a calendar shared with their group out of their home.
    async fn declined(&self, r: &Rec, id: &str) -> Result<(), Skip> {
        let gone = Skip::Never("shares were declined by their recipient");
        let (owner, with) = (r.text("owner"), r.text("with_principal"));
        let (Some(owner), Some(with), "calendar") = (
            owner.strip_prefix("principals/users/"),
            with.strip_prefix("principals/users/"),
            r.text("type").as_str(),
        ) else {
            return Err(gone);
        };
        let pool = self.dst.pool.as_ref();
        let (by, user) = (self.people.find(owner)?, self.people.find(with)?);
        let uri = format!("{}_shared_by_{owner}", r.text("uri"));
        let Some(calendar) = collections::shared_as(pool, user, &uri).await.map_err(db)? else {
            return Err(gone);
        };
        collections::leave(pool, calendar, user).await.map_err(db)?;
        self.record("dav", id, by, Some(user), None).await?;
        Ok(())
    }

    /// The names, colours and settings recipients gave to calendars shared
    /// with them.
    async fn own_names(&mut self) -> Result<(), String> {
        for (uid, user) in self.people.sorted() {
            let home = format!("calendars/{uid}/");
            let rows = self
                .src
                .rows(
                    "SELECT propertypath, propertyname, propertyvalue FROM {properties} \
                     WHERE userid = ? AND propertyname IN (?, ?)",
                    &[
                        Arg::S(&uid),
                        Arg::S("{DAV:}displayname"),
                        Arg::S("{http://apple.com/ns/ical/}calendar-color"),
                    ],
                )
                .await?;
            for r in rows {
                let path = r.text("propertypath");
                let Some(uri) = path.strip_prefix(&home) else {
                    continue;
                };
                let name = r.text("propertyname").ends_with("displayname");
                let key = format!("{path}\n{name}");
                if self.done.contains(&("own_name".to_owned(), key.clone())) {
                    continue;
                }
                let pool = self.dst.pool.as_ref();
                // Not (yet) shared with them here.
                let Some(calendar) = collections::shared_as(pool, user, uri).await.map_err(db)?
                else {
                    continue;
                };
                let value = r.text("propertyvalue");
                let (name, color) = if name {
                    (Some(value.as_str()), None)
                } else {
                    (None, Some(value.as_str()))
                };
                collections::customise(pool, calendar, user, name, color)
                    .await
                    .map_err(db)?;
                self.record("own_name", &key, user, None, Some(calendar))
                    .await?;
            }
            for (uri, settings) in pim::calendar_properties(self.src, &uid).await? {
                let key = format!("{home}{uri}\nsettings");
                if self.done.contains(&("own_name".to_owned(), key.clone())) {
                    continue;
                }
                let pool = self.dst.pool.as_ref();
                // Those of the account's own calendars came with them.
                if let Some(calendar) =
                    collections::shared_as(pool, user, &uri).await.map_err(db)?
                {
                    calendar_settings::save(pool, calendar, user, &settings)
                        .await
                        .map_err(db)?;
                    self.record("own_name", &key, user, None, Some(calendar))
                        .await?;
                }
            }
        }
        Ok(())
    }

    /// Reminders accounts set on files shared with them.
    async fn reminders(&mut self) -> Result<(), String> {
        for (uid, user) in self.people.sorted() {
            for r in reminders::list(self.src, &uid, false).await? {
                let key = format!("{uid}\n{}", r.fileid);
                if self.is_done("reminder", &key) {
                    continue;
                }
                let saved = self.reminder(user, &key, r.fileid, r.due).await;
                self.settle(
                    &format!("reminder of '{uid}' on file {}", r.fileid),
                    saved,
                    |o| &mut o.reminders,
                );
            }
        }
        Ok(())
    }

    async fn reminder(
        &self,
        user: Uuid,
        key: &str,
        fileid: i64,
        due: Result<DateTime<Utc>, String>,
    ) -> Result<(), Skip> {
        let Some(object) = self.object(fileid).await? else {
            return Err(Skip::Never(
                "reminders are on files that are not here (yet); a later run looks again",
            ));
        };
        // Whether the account may see the file is asked when it is due.
        let (Object::File(item) | Object::Folder(item)) = object;
        crate::inplace::reminders::save(&self.dst.pool, user, fileid, object, due?)
            .await
            .map_err(db)?;
        self.record("reminder", key, user, None, Some(item)).await?;
        Ok(())
    }

    /// Favourites on files somebody shared with the account.
    async fn favorites(&mut self) -> Result<(), String> {
        for (uid, user) in self.people.sorted() {
            for fileid in favorites::shared(self.src, &uid).await? {
                let key = format!("{uid}\n{fileid}");
                if self.is_done("favorite", &key) {
                    continue;
                }
                let saved = self.favorite(user, &key, fileid).await;
                self.settle(
                    &format!("favourite of '{uid}' on file {fileid}"),
                    saved,
                    |o| &mut o.favorites,
                );
            }
        }
        Ok(())
    }

    async fn favorite(&self, user: Uuid, key: &str, fileid: i64) -> Result<(), Skip> {
        let (resource, kind) = match self.object(fileid).await? {
            Some(Object::File(id)) => (Resource::File(id), "file"),
            Some(Object::Folder(id)) => (Resource::Folder(id), "folder"),
            None => {
                return Err(Skip::Never(
                    "favourites are on files that are not here (yet); a later run looks again",
                ));
            }
        };
        // Nextcloud keeps the mark when a share ends.
        let seen = self
            .dst
            .authz
            .check(Subject::User(user), Permission::Read, resource)
            .await
            .map_err(|e| e.to_string())?;
        if !seen {
            return Err(Skip::Never(
                "favourites are on files no longer shared with the account",
            ));
        }
        sqlx::query(
            "INSERT INTO auth.user_favorites (user_id, item_id, item_type) VALUES ($1, $2, $3)
             ON CONFLICT DO NOTHING",
        )
        .bind(user)
        .bind(resource.id().to_string())
        .bind(kind)
        .execute(self.dst.pool.as_ref())
        .await
        .map_err(db)?;
        self.record("favorite", key, user, None, Some(resource.id()))
            .await?;
        Ok(())
    }

    /// Files accounts locked for others.
    async fn locks(&mut self) -> Result<(), String> {
        for (uid, user) in self.people.sorted() {
            for l in locks::list(self.src, &uid, false).await? {
                if self.is_done("lock", &l.token) {
                    continue;
                }
                let saved = self.lock(user, &l).await;
                self.settle(
                    &format!("lock of '{uid}' on file {}", l.fileid),
                    saved,
                    |o| &mut o.locks,
                );
            }
        }
        Ok(())
    }

    async fn lock(&self, user: Uuid, l: &locks::Lock) -> Result<(), Skip> {
        let Some(Object::File(file)) = self.object(l.fileid).await? else {
            return Err(Skip::Never(
                "locks are on files that are not here (yet); a later run looks again",
            ));
        };
        crate::inplace::file_locks::adopt(&self.dst.pool, file, user, &l.token, l.created)
            .await
            .map_err(db)?;
        self.record("lock", &l.token, user, None, Some(file))
            .await?;
        Ok(())
    }

    /// Rules that ask for a group, and what came to Nextcloud since.
    async fn tag_rules(&mut self) -> Result<(), String> {
        let names: HashMap<String, String> = sqlx::query_as::<_, (String, String)>(
            "SELECT i.gid, g.name::text FROM inplace.nc_import_groups i
               JOIN auth.subject_groups g ON g.id = i.group_id",
        )
        .fetch_all(self.dst.pool.as_ref())
        .await
        .map_err(db)?
        .into_iter()
        .collect();
        let people = self.people.sorted();
        let owners = std::iter::once(flow::Owner::Everyone)
            .chain(people.iter().map(|(u, id)| flow::Owner::Account(u, *id)));
        for owner in owners {
            let done = flow::import(self.src, self.dst, owner, Some(&names)).await?;
            self.out.tag_rules += done.rules;
            self.out.notes.extend(done.notes);
        }
        Ok(())
    }

    /// What is about files of others: read marks on comments, and the rest
    /// of the accounts' activity streams.
    async fn activities(&mut self) -> Result<(), String> {
        for (uid, user) in self.people.sorted() {
            comments::markers(self.src, self.dst, &uid, user).await?;
            let all = self.people.all.iter().cloned();
            let out = activity::carry(self.src, self.dst, &uid, &self.people.here, all).await?;
            self.out.activities += out.added;
            for (owner, n) in out.waiting {
                *self.out.waiting.entry(owner).or_default() += n;
            }
        }
        Ok(())
    }

    /// Whom the accounts' albums are shared with, and the photos those added.
    async fn albums(&mut self) -> Result<(), String> {
        for (uid, user) in self.people.sorted() {
            for p in albums::photos(self.src, &uid, false).await? {
                let key = format!("{}\n{}", p.album, p.fileid);
                if self.is_done("photo", &key) {
                    continue;
                }
                let added = self.photo(user, &key, &p).await;
                self.settle(
                    &format!("file {} in an album of '{uid}'", p.fileid),
                    added,
                    |o| &mut o.photos,
                );
            }
            for c in albums::collaborators(self.src, &uid).await? {
                let key = format!("{}\n{}\n{}", c.album, c.kind, c.id);
                if self.is_done("album", &key) {
                    continue;
                }
                let shared = self.collaborator(user, &key, &c).await;
                self.settle(&format!("an album share of '{uid}'"), shared, |o| {
                    &mut o.albums
                });
            }
        }
        Ok(())
    }

    async fn photo(&self, user: Uuid, key: &str, p: &Photo) -> Result<(), Skip> {
        let file = match self.object(p.fileid).await? {
            Some(Object::File(id)) => id,
            _ => {
                return Err(Skip::Never(
                    "photos in albums are files that are not here (yet); a later run looks again",
                ));
            }
        };
        let Some(album) = albums::find(self.dst, p.album).await? else {
            return Err(Skip::Never("photos were in albums deleted in Enoiko"));
        };
        let Some(owner) = &p.owner else {
            return Err(Skip::Never(
                "photos in albums are of others, and Nextcloud does not say who added them",
            ));
        };
        let by = self.people.find(owner)?;
        albums::add(self.dst, album, file, p.added, Some(by)).await?;
        self.record("photo", key, user, Some(by), None).await?;
        Ok(())
    }

    async fn collaborator(&self, owner: Uuid, key: &str, c: &Collaborator) -> Result<(), Skip> {
        const UNKNOWN: Skip = Skip::Never("album shares are with something Enoiko does not know");
        let (mut user, mut group, mut link) = (None, None, None);
        match c.kind {
            Collaborator::USER => user = Some(self.people.find(&c.id)?),
            Collaborator::GROUP => match self.group_subject(&c.id)? {
                Subject::Group(id) => group = Some(id),
                _ => return Err(UNKNOWN),
            },
            Collaborator::LINK => link = Some(&c.id),
            _ => return Err(UNKNOWN),
        }
        let Some(album) = albums::find(self.dst, c.album).await? else {
            return Err(Skip::Never("album shares were of albums deleted in Enoiko"));
        };
        sqlx::query(
            "INSERT INTO inplace.nc_album_collaborators (album_id, user_id, group_id, link_token)
             VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
        )
        .bind(album)
        .bind(user)
        .bind(group)
        .bind(link)
        .execute(self.dst.pool.as_ref())
        .await
        .map_err(db)?;
        self.record("album", key, owner, user, None).await?;
        Ok(())
    }

    /// What one of Nextcloud's fileids became.
    async fn object(&self, fileid: i64) -> Result<Option<Object>, String> {
        let row = sqlx::query_as::<_, (String, Uuid)>(
            "SELECT object_type, object_id FROM storage.nextcloud_object_ids WHERE id = $1",
        )
        .bind(fileid)
        .fetch_optional(self.dst.pool.as_ref())
        .await
        .map_err(db)?;
        Ok(row.map(|(kind, id)| match kind.as_str() {
            "file" => Object::File(id),
            _ => Object::Folder(id),
        }))
    }
}

/// A group id as an Enoiko group name: ASCII letters, digits, `.`, `_`, `-`,
/// starting with a letter or digit, 64 at most. Leaves room for a number.
fn group_name(gid: &str) -> String {
    let mut out = String::new();
    for c in gid.chars() {
        match c {
            'ä' => out.push_str("ae"),
            'ö' => out.push_str("oe"),
            'ü' => out.push_str("ue"),
            'ß' => out.push_str("ss"),
            c if c.is_ascii_alphanumeric() || matches!(c, '.' | '_') => out.push(c),
            _ if out.ends_with('-') => {}
            _ => out.push('-'),
        }
    }
    let name = out.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    let name: String = name.chars().take(58).collect();
    if name.is_empty() {
        "group".into()
    } else {
        name
    }
}

/// What a link allows, as the share API says it: always sharing on with the
/// right to read, and for a file neither adding nor deleting.
fn link_bits(bits: i64, is_folder: bool) -> Option<i64> {
    let bits = if is_folder {
        bits & 31
    } else {
        bits & 31 & !(CREATE | DELETE)
    };
    match (bits & READ != 0, bits & CREATE != 0) {
        (true, _) => Some(bits | SHARE),
        (false, true) => Some(CREATE),
        (false, false) => None,
    }
}

/// Whether a share's attributes forbid downloading. The database holds
/// `[["permissions","download",false]]`, not the objects the API speaks.
fn download_forbidden(attributes: &str) -> bool {
    let Ok(serde_json::Value::Array(list)) = serde_json::from_str(attributes) else {
        return false;
    };
    list.iter()
        .any(|a| a[0] == "permissions" && a[1] == "download" && a[2] == false)
}

/// The database's attributes as the objects the API speaks.
fn as_the_api_says(attributes: &str) -> String {
    let list: Vec<(String, String, serde_json::Value)> =
        serde_json::from_str(attributes).unwrap_or_default();
    let objects = list
        .into_iter()
        .map(|(scope, key, value)| serde_json::json!({"scope": scope, "key": key, "value": value}));
    serde_json::Value::from_iter(objects).to_string()
}

fn db(e: sqlx::Error) -> String {
    format!("Enoiko database: {e}")
}

#[cfg(test)]
mod tests {
    use super::*;

    // A file drop taken for a readable link would show what was uploaded.
    #[test]
    fn a_link_allows_what_the_share_api_said_it_did() {
        for (stored, folder, file) in [
            (1, Some(17), Some(17)),
            (17, Some(17), Some(17)),
            (4, Some(4), None),
            (15, Some(31), Some(19)),
            (31, Some(31), Some(19)),
            (0, None, None),
            (2, None, None),
        ] {
            assert_eq!(link_bits(stored, true), folder, "{stored}");
            assert_eq!(link_bits(stored, false), file, "{stored}");
        }
    }

    #[test]
    fn group_ids_become_valid_names() {
        for (gid, name) in [
            ("family", "family"),
            ("Familie Müller & Söhne", "Familie-Mueller-Soehne"),
            ("_x_", "x"),
            ("日本", "group"),
        ] {
            assert_eq!(group_name(gid), name);
            SubjectGroup::validate_name(name).unwrap();
        }
        assert!(group_name(&"x".repeat(64)).len() < 60);
    }

    #[test]
    fn a_share_without_download_is_recognised() {
        assert!(download_forbidden(r#"[["permissions","download",false]]"#));
        assert!(!download_forbidden(r#"[["permissions","download",true]]"#));
        assert!(!download_forbidden(""));
    }

    // Regression: of a mail to two people only the first was kept.
    #[test]
    fn everyone_a_share_was_mailed_to_is_found() {
        let stored = r#"[["shareWith","emails",["a@example.com","b@example.com"]]]"#;
        let sent = Sent::read("a@example.com", Some(&as_the_api_says(stored))).unwrap();
        assert_eq!(sent.others, ["b@example.com"]);
        assert_eq!(as_the_api_says(""), "[]");
    }
}
