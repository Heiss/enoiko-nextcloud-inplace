//! The activity stream: what happened to an account's files and shares.
//!
//! Entries keep Nextcloud's ids, so the order holds whenever they arrive.
//! Those on files of accounts that are not here yet wait for the shares step
//! (`super::shares`), which looks at every account again.
//!
//! Decision: `inplace/docs/decisions/nc-activity.md`.

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::Utc;
use serde::Serialize;
use serde_json::Value;
use sqlx::types::Json;
use uuid::Uuid;

use super::source::{Arg, Rec, Source};
use super::target::Target;
use crate::inplace::activity::{KEEP_DAYS, kind};

/// Room left above Nextcloud's highest activity id, for what happens there
/// while accounts move one after the other.
const ID_GAP: i64 = 10_000_000;

const APPS: &str = "'files', 'files_sharing', 'sharebymail', 'comments'";

#[derive(Default)]
pub struct Outcome {
    pub added: u64,
    /// Accounts whose files the rest is about, and how much that is.
    pub waiting: BTreeMap<String, u64>,
    /// On something Enoiko's stream does not know.
    pub left: i64,
}

/// What an entry says, without the item it is about.
#[derive(Debug, Default, PartialEq)]
struct Event {
    kind: &'static str,
    /// Paths as the stream stores them: no slash at either end.
    path: String,
    old_path: Option<String>,
    /// The folder something was moved to: Nextcloud's id and its path.
    dest: Option<(i64, String)>,
    /// `user`, `group`, `mail` or `token` (a public link), and its name.
    with: Option<(&'static str, String)>,
    /// The comment it is about; they keep Nextcloud's ids, too.
    comment: Option<i64>,
}

/// One row of `inplace.nc_activity`.
#[derive(Serialize)]
struct Row {
    activity_id: i64,
    affected_user: Uuid,
    actor: Option<Uuid>,
    actor_name: String,
    kind: &'static str,
    object_kind: String,
    object_id: Uuid,
    path: String,
    old_path: Option<String>,
    dest_folder: Option<Uuid>,
    dest_path: Option<String>,
    subject_type: Option<&'static str>,
    subject_id: Option<Uuid>,
    subject_name: Option<String>,
    comment_id: Option<i64>,
    at: i64,
}

/// Carry over the stream of `uid`, as far as it is not here already.
/// `here`: the imported accounts, `uid` among them; `all`: Nextcloud's.
pub async fn carry(
    src: &Source,
    dst: &Target,
    uid: &str,
    here: &HashMap<String, Uuid>,
    all: impl IntoIterator<Item = String>,
) -> Result<Outcome, String> {
    let mut out = Outcome::default();
    let Some(&user) = here.get(uid) else {
        return Ok(out);
    };
    if !src.has_table("activity").await? {
        return Ok(out);
    }
    reserve_ids(src, dst).await?;
    // Entries others brought along name this account, which was not here yet
    // or has another id since it was imported again.
    sqlx::query(
        "UPDATE inplace.nc_activity
            SET actor = CASE WHEN actor_name = $2 THEN $1 ELSE actor END,
                subject_id = CASE WHEN subject_type = 'user' AND subject_name = $2
                                  THEN $1 ELSE subject_id END
          WHERE (actor_name = $2 AND actor IS DISTINCT FROM $1)
             OR (subject_type = 'user' AND subject_name = $2 AND subject_id IS DISTINCT FROM $1)",
    )
    .bind(user)
    .bind(uid)
    .execute(dst.pool.as_ref())
    .await
    .map_err(db)?;

    let since = Utc::now().timestamp() - i64::from(KEEP_DAYS) * 86_400;
    out.left = src
        .rows(
            &format!(
                "SELECT COUNT(*) AS n FROM {{activity}} \
                 WHERE affecteduser = ? AND \"timestamp\" > ? AND app NOT IN ({APPS})"
            ),
            &[Arg::S(uid), Arg::I(since)],
        )
        .await?
        .first()
        .map_or(0, |r| r.int("n"));

    let owners: HashMap<String, String> =
        all.into_iter().map(|u| (src.storage_key(&u), u)).collect();
    let mut events = Vec::new();
    let mut folders = HashSet::new();
    let entry = |e: Rec| {
        let actor = e.text("actor");
        let Some(mut event) = event(
            &e.text("subject"),
            &e.text("subjectparams"),
            &e.text("file"),
            uid,
            e.int("fileid"),
        ) else {
            out.left += 1;
            return;
        };
        if event.kind == kind::COMMENTED {
            event.comment = comment_id(&e.text("messageparams"));
        }
        if event.with.is_some() && links_into(&e.text("link"), &event.path) {
            folders.insert(e.int("fileid"));
        }
        // A file nobody has any more keeps its place in the stream.
        match e.opt("storage").and_then(|s| owners.get(&s)) {
            Some(owner) if !here.contains_key(owner) => {
                *out.waiting.entry(owner.clone()).or_default() += 1;
            }
            _ => events.push((e.int("id"), e.int("at"), e.int("fileid"), actor, event)),
        }
    };
    src.each(
            &format!(
                "SELECT int(a.activity_id) AS id, int(a.\"timestamp\") AS at, a.\"user\" AS actor, \
                        a.subject, a.subjectparams, a.messageparams, a.file, a.link, int(a.object_id) AS fileid, \
                        s.id AS storage \
                 FROM {{activity}} a LEFT JOIN {{filecache}} f ON f.fileid = a.object_id \
                 LEFT JOIN {{storages}} s ON s.numeric_id = f.storage \
                 WHERE a.affecteduser = ? AND a.\"timestamp\" > ? AND a.app IN ({APPS}) \
                 ORDER BY a.activity_id"
            ),
            &[Arg::S(uid), Arg::I(since)],
            entry,
        )
        .await?;

    for part in events.chunks(5000) {
        let items: HashSet<i64> = part.iter().map(|(_, _, f, ..)| *f).collect();
        let targets = part.iter().filter_map(|(.., e)| Some(e.dest.as_ref()?.0));
        let ids = objects(dst, &items, &folders, targets).await?;
        let rows: Vec<Row> = part
            .iter()
            .filter_map(|(id, at, fileid, actor, e)| {
                let (object_kind, object_id) = ids.get(fileid)?.clone();
                let dest = e.dest.as_ref();
                Some(Row {
                    activity_id: *id,
                    affected_user: user,
                    actor: here.get(actor).copied(),
                    actor_name: actor.clone(),
                    kind: e.kind,
                    object_kind,
                    object_id,
                    path: e.path.clone(),
                    old_path: e.old_path.clone(),
                    dest_folder: dest
                        .and_then(|(id, _)| ids.get(id))
                        .filter(|(kind, _)| kind == "folder")
                        .map(|(_, id)| *id),
                    dest_path: dest.map(|(_, p)| p.clone()),
                    subject_type: e.with.as_ref().map(|(t, _)| *t),
                    subject_id: e
                        .with
                        .as_ref()
                        .filter(|(t, _)| *t == "user")
                        .and_then(|(_, name)| here.get(name).copied()),
                    subject_name: e.with.as_ref().map(|(_, name)| name.clone()),
                    comment_id: e.comment,
                    at: *at,
                })
            })
            .collect();
        out.added += sqlx::query(
            "INSERT INTO inplace.nc_activity
                 (activity_id, affected_user, actor, actor_name, kind, object_kind, object_id,
                  path, old_path, dest_folder, dest_path, subject_type, subject_id, subject_name,
                  comment_id, at)
             SELECT activity_id, affected_user, actor, actor_name, kind, object_kind, object_id,
                    path, old_path, dest_folder, dest_path, subject_type, subject_id, subject_name,
                    comment_id, to_timestamp(at)
               FROM jsonb_to_recordset($1) AS r(
                    activity_id bigint, affected_user uuid, actor uuid, actor_name text, kind text,
                    object_kind text, object_id uuid, path text, old_path text, dest_folder uuid,
                    dest_path text, subject_type text, subject_id uuid, subject_name text,
                    comment_id bigint, at bigint)
             ON CONFLICT (activity_id) DO NOTHING",
        )
        .bind(Json(rows))
        .execute(dst.pool.as_ref())
        .await
        .map_err(db)?
        .rows_affected();
    }
    Ok(out)
}

/// Read one entry. The subjects and their parameters are as measured on
/// 35.0.4; `None` for one that is not known here.
fn event(subject: &str, params: &str, file: &str, me: &str, fileid: i64) -> Option<Event> {
    let params: Value = serde_json::from_str(params).ok()?;
    let name = |n: usize| params.get(n).and_then(Value::as_str).map(str::to_owned);
    let mut e = Event {
        path: trimmed(file),
        ..Event::default()
    };
    let (what, by_other) = match subject.strip_suffix("_by") {
        Some(what) => (what, true),
        None => (subject.strip_suffix("_self").unwrap_or(subject), false),
    };
    // The other account comes second, before the rest.
    let after = if by_other { 2 } else { 1 };
    e.kind = match what {
        "created" => kind::CREATED,
        "changed" => kind::CHANGED,
        "deleted" => kind::DELETED,
        "restored" => kind::RESTORED,
        "renamed" | "moved" => {
            e.old_path = Some(item(params.get(after)?)?.1);
            let (id, path) = item(params.get(0)?)?;
            if what == "renamed" {
                kind::RENAMED
            } else {
                // Moved and renamed at once names the item, not the folder.
                e.dest = (id != fileid).then_some((id, path));
                kind::MOVED
            }
        }
        "created_public" => kind::PUBLIC_CREATED,
        "public_shared_file_downloaded" => kind::DOWNLOADED,
        "added_favorite" | "removed_favorite" => {
            // `files/<uid>/…`
            e.path = file
                .strip_prefix(&format!("files/{me}/"))
                .map_or_else(|| trimmed(file), trimmed);
            if what == "added_favorite" {
                kind::FAVORITED
            } else {
                kind::UNFAVORITED
            }
        }
        "add_comment_subject" => {
            e.path = trimmed(params.get("filePath")?.as_str()?);
            kind::COMMENTED
        }
        // "{actor} shared {file} with you", and its end.
        "shared_with" | "unshared" if by_other => {
            e.with = Some(("user", me.to_owned()));
            if what == "unshared" {
                kind::UNSHARED
            } else {
                kind::SHARED
            }
        }
        "self_unshared" => kind::LEFT,
        _ => {
            let (kind, with) = [
                ("reshared_", kind::SHARED),
                ("shared_", kind::SHARED),
                ("unshared_", kind::UNSHARED),
            ]
            .iter()
            .find_map(|(p, k)| Some((*k, what.strip_prefix(p)?)))?;
            e.with = Some(match with {
                "user" => ("user", name(after)?),
                "group" => ("group", name(after)?),
                "link" => ("token", String::new()),
                // Here the address comes second for everybody.
                "with_email" => ("mail", name(1)?),
                _ => return None,
            });
            kind
        }
    };
    // Nextcloud wrote some without a path, and shows none of them.
    (!e.path.is_empty()).then_some(e)
}

/// `{"commentId":"4"}`
fn comment_id(params: &str) -> Option<i64> {
    let params: Value = serde_json::from_str(params).ok()?;
    params.get("commentId")?.as_str()?.parse().ok()
}

/// `{"<fileid>": "<path>"}`
fn item(v: &Value) -> Option<(i64, String)> {
    let (id, path) = v.as_object()?.iter().next()?;
    Some((id.parse().ok()?, trimmed(path.as_str()?)))
}

/// Whether the link of an entry on a share leads into the item rather than
/// next to it: the only trace, once it is gone, that it was a folder.
fn links_into(link: &str, path: &str) -> bool {
    link.split_once("?dir=/").is_some_and(|(_, dir)| {
        !path.is_empty() && urlencoding::decode(dir).is_ok_and(|dir| dir == path)
    })
}

fn trimmed(path: &str) -> String {
    path.trim_matches('/').to_owned()
}

/// What Nextcloud's file ids stand for. An item that is gone gets an id of
/// its own, so the entry still names it and lists with others about it.
/// `folders`: those among `items` known to be one. `targets`: folders things
/// were moved to; only looked up.
async fn objects(
    dst: &Target,
    items: &HashSet<i64>,
    folders: &HashSet<i64>,
    targets: impl Iterator<Item = i64>,
) -> Result<HashMap<i64, (String, Uuid)>, String> {
    let items: Vec<i64> = items.iter().copied().collect();
    let kinds: Vec<&str> = items
        .iter()
        .map(|i| {
            if folders.contains(i) {
                "folder"
            } else {
                "file"
            }
        })
        .collect();
    sqlx::query(
        "INSERT INTO storage.nextcloud_object_ids (id, object_type, object_id)
         SELECT id, kind, gen_random_uuid()
           FROM unnest($1::bigint[], $2::text[]) AS i(id, kind)
         ON CONFLICT DO NOTHING",
    )
    .bind(&items)
    .bind(&kinds)
    .execute(dst.pool.as_ref())
    .await
    .map_err(db)?;
    let wanted: Vec<i64> = items.into_iter().chain(targets).collect();
    Ok(sqlx::query_as::<_, (i64, String, Uuid)>(
        "SELECT id, object_type, object_id FROM storage.nextcloud_object_ids WHERE id = ANY($1)",
    )
    .bind(&wanted)
    .fetch_all(dst.pool.as_ref())
    .await
    .map_err(db)?
    .into_iter()
    .map(|(id, kind, object)| (id, (kind, object)))
    .collect())
}

/// Keep the ids Enoiko gives its own entries above all of Nextcloud's, so
/// that new entries come after old ones and clients that remember the last
/// one they saw go on from there.
async fn reserve_ids(src: &Source, dst: &Target) -> Result<(), String> {
    let highest = src
        .rows("SELECT int(MAX(activity_id)) AS n FROM {activity}", &[])
        .await?
        .first()
        .map_or(0, |r| r.int("n"));
    let moves = ["UPDATE inplace.nc_activity SET activity_id = activity_id + $1"];
    dst.reserve_ids(
        "inplace.nc_activity",
        "activity_id",
        highest,
        ID_GAP,
        &moves,
    )
    .await
}

fn db(e: sqlx::Error) -> String {
    format!("Enoiko database: {e}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(subject: &str, params: &str, file: &str) -> Event {
        event(subject, params, file, "Alice", 7).unwrap()
    }

    // Rows as Nextcloud 35.0.4 wrote them. The order of the parameters
    // differs between one's own entries and those by others.
    #[test]
    fn reads_changes_to_files() {
        let e = read("changed_by", r#"[{"7":"\/m\/f.txt"},"bob"]"#, "/m/f.txt");
        assert_eq!((e.kind, e.path.as_str()), (kind::CHANGED, "m/f.txt"));

        let e = read(
            "renamed_by",
            r#"[{"7":"\/m\/h"},"bob",{"7":"\/m\/g"}]"#,
            "/m/h",
        );
        assert_eq!(
            (e.kind, e.old_path.as_deref(), e.dest),
            (kind::RENAMED, Some("m/g"), None)
        );

        let e = read(
            "moved_self",
            r#"[{"5":"\/m\/sub\/"},{"7":"\/\/h"}]"#,
            "/m/sub/h",
        );
        assert_eq!(e.kind, kind::MOVED);
        assert_eq!(e.old_path.as_deref(), Some("h"));
        assert_eq!(e.dest, Some((5, "m/sub".into())));

        // Renamed on the way: Nextcloud names the item itself.
        let e = read("moved_self", r#"[{"7":"\/\/out"},{"7":"\/m\/i"}]"#, "//out");
        assert_eq!((e.path.as_str(), e.dest), ("out", None));

        let e = read(
            "added_favorite",
            r#"{"id":7,"path":"files\/Alice\/m\/f"}"#,
            "files/Alice/m/f",
        );
        assert_eq!((e.kind, e.path.as_str()), (kind::FAVORITED, "m/f"));
        let e = read("created_public", r#"[{"7":"\/m\/p"},""]"#, "/m/p");
        assert_eq!(e.kind, kind::PUBLIC_CREATED);
        // A comment has its path elsewhere, and `file` is empty.
        let e = read(
            "add_comment_subject",
            r#"{"actor":"bob","fileId":7,"filePath":"m\/f.txt"}"#,
            "",
        );
        assert_eq!((e.kind, e.path.as_str()), (kind::COMMENTED, "m/f.txt"));
        assert_eq!(comment_id(r#"{"commentId":"4"}"#), Some(4));
    }

    #[test]
    fn reads_shares() {
        let with = |s: &str, p: &str| {
            let e = read(s, p, "/m");
            (e.kind, e.with.map(|(t, n)| format!("{t}:{n}")))
        };
        let some = |s: &str| Some(s.to_owned());
        assert_eq!(
            with("shared_user_self", r#"[{"7":"\/m"},"bob"]"#),
            (kind::SHARED, some("user:bob"))
        );
        assert_eq!(
            with("reshared_group_by", r#"[{"7":"\/m"},"bob","family"]"#),
            (kind::SHARED, some("group:family"))
        );
        assert_eq!(
            with("shared_with_by", r#"[{"7":"\/m"},"bob"]"#),
            (kind::SHARED, some("user:Alice"))
        );
        assert_eq!(
            with("unshared_by", r#"[{"7":"\/m"},"bob"]"#),
            (kind::UNSHARED, some("user:Alice"))
        );
        assert_eq!(
            with("self_unshared", r#"[{"7":"\/m"},"Alice"]"#),
            (kind::LEFT, None)
        );
        assert_eq!(
            with("unshared_link_by", r#"[{"7":"\/m"},"bob"]"#),
            (kind::UNSHARED, some("token:"))
        );
        assert_eq!(
            with("shared_with_email_by", r#"["\/m","x@example.org","bob"]"#),
            (kind::SHARED, some("mail:x@example.org"))
        );
        assert_eq!(
            with("unshared_with_email_self", r#"[null,"x@example.org"]"#),
            (kind::UNSHARED, some("mail:x@example.org"))
        );
    }

    #[test]
    fn a_shared_folder_is_known_by_its_link() {
        let to = |dir: &str| format!("http://localhost/apps/files/?dir=/{dir}");
        assert!(links_into(
            &to("Empty%20folder%20%282%29"),
            "Empty folder (2)"
        ));
        assert!(!links_into(&to("Documents"), "Documents/plan.md"));
        assert!(!links_into(&to(""), "plan.md"));
        assert!(!links_into("", ""));
    }

    // One this version does not know is counted, not guessed at.
    #[test]
    fn unknown_entries_are_left() {
        assert_eq!(event("shared_with_circle", "[]", "/m", "Alice", 7), None);
        assert_eq!(event("renamed_self", "[]", "/m", "Alice", 7), None);
        let nameless = r#"[null,"x@example.org"]"#;
        assert_eq!(
            event("unshared_with_email_self", nameless, "", "Alice", 7),
            None
        );
        assert_eq!(event("created_self", "no json", "/m", "Alice", 7), None);
    }
}
