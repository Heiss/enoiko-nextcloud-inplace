---
type: Decision
title: Activity app, recorded from the file tables
description: How the fork answers Nextcloud's activity API (stream, filters, paging) and where events come from.
tags: [activity, compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-22T12:30:00Z" }
---

# Context

The desktop client's activity tab, the Android and iOS apps and the web
sidebar read `/ocs/v2.php/apps/activity/api/v2/activity`. Enoiko has no
activity stream, so after the move these views would be empty. The
capabilities block `activity` is one of the gaps in `core.capabilities`.

Measured on the reference (35.0.4, activity 8.0.0):

* `GET .../activity[/{filter}]?since=&limit=&sort=&object_type=&object_id=`
  answers newest first. Each entry has `activity_id`, `app`, `type`,
  `user` (the actor), `subject`, `subject_rich` (`["You created {file}",
  {file: {type: file, id, name, path, link}}]`), `message`,
  `message_rich`, `object_type: files`, `object_id`, `object_name`
  (path with a leading `/`), `objects`, `link`, `icon`, `datetime`.
* Paging: `X-Activity-Last-Given` and a
  `Link: <...?since=<last>&limit=&sort=desc>; rel="next"` header;
  `X-Activity-First-Known` (the first row picked) only on a page without
  `since`. `since` counts down; `sort=asc` picks the next rows upwards
  but still lists the page newest first. Nothing more to give is `304`
  with an empty body. An unknown filter is `404`; `/activity/filter` with
  `object_type=files&object_id=` is the view of one item.
* A run of the same kind by the same person is folded into one entry
  ("You created a, b, c and d", `objects` lists them all).
* Filters (`/activity/filters`): all, focused, self, by, circles,
  files_favorites, files, security, files_sharing, calendar,
  calendar_todo, comments, contacts.
* One row per affected user. When Alice uploads into a folder Bob shared
  with her, Bob sees "@Alice created actshare/fromalice.txt" and Alice
  sees "You created actshare/fromalice.txt"; each path is the one in
  that user's own tree. A share gives a row to both sides ("You shared
  X with @Alice", "@bob shared X with you").
* A rename is `file_changed` with subject "You renamed {oldfile} to
  {newfile}"; an overwrite is `file_changed` "You changed {file}"; an
  upload is `file_created`.
* A comment is `app: comments`, `type: comments`: "You commented on
  {file}" for the author, "{author} commented on {file}" for the others,
  with the plain subject naming the author without `@`. The text is the
  `message`; `object_name` and `link` are empty. A deleted comment keeps
  its entry with an empty message. The "File changes" filter leaves
  comments out; the "Comments" filter shows only them.
* Capability: `{"activity": {"apiv2": ["filters", "filters-api",
  "previews", "rich-strings"]}}`.

# Decision

* **Events come from the database, not the message bus.** Row triggers on
  `storage.files` and `storage.folders` write a small row into
  `inplace.nc_activity_queue` in the same transaction as the change:
  file id, kind (created, changed, renamed, moved, deleted, restored),
  actor (`created_by` / `content_modified_by` / `updated_by`), the old
  name or folder where it matters, and the time. This is lossless and
  covers every door (REST, WebDAV, Nextcloud, importer) without a seam;
  the bus is best effort and has no event for an overwrite.
* **Comments** (layer step 19) are queued by a trigger on
  `inplace.nc_comments`, so they reach the same users as a change to the
  item. The entry keeps the comment's id, not its text: the text is read
  when the stream is shown, so a deleted comment leaves no copy behind.
* Triggers only fire when the columns that mean the change actually
  move (`content_modified_at`, `name`, `folder_id`, `is_trashed`), and
  only when `updated_at` moves too. Upstream backfills do not touch
  `updated_at`, so a bulk migration does not flood every stream; an
  upstream migration that does must be read for this on every sync.
  The importer sets `SET LOCAL inplace.no_activity = 'on'` in its
  transactions (it carries Nextcloud's own activity over instead).
* **Fan-out is a background job.** A worker drains the queue every few
  seconds, works out who sees the item (the owner and everyone with a
  grant on it or an ancestor, the same set `share_mounts` mounts) and the
  path in each one's tree, and writes `inplace.nc_activity` rows, one per
  affected user, with the rendered parameters. The read path is then one
  indexed range scan per caller: `(affected_user, activity_id DESC)`.
* A folder trash writes one row for the folder, not one per file in it,
  as on Nextcloud.
* Paths are taken in the trigger, as they were at the time of the change,
  not when the worker gets to the row. Nothing in a trigger may fail a
  user's write: the queue takes NULLs and the worker skips what it
  cannot place.
* Folding runs of the same kind into one entry is not done yet; each
  change is its own entry, which clients show as a longer list.
* Text is English. Nextcloud renders in the reader's language.
* Rows older than a year are swept daily (Nextcloud's default
  `activity_expire_days` is 365).
* **Steps.** 1: own files (created, changed, renamed, moved, deleted,
  restored), the stream with paging, the object view and the `all`,
  `self`, `by`, `files` filters, and the capability block (done;
  layer schema step 14, `src/inplace/activity.rs`, `test_activity.py`).
  2: shared items for every affected user and share events
  (`files_sharing`) (done, same step: a trigger on `storage.role_grants`;
  the worker counts only grants that existed when the change happened,
  picks the deepest share per recipient and writes the path as mounted
  there). 3: favourites,
  calendar, contacts and security filters. The importer carries
  `oc_activity` over (done, below).
* **What the importer brings** (`src/inplace/import/activity.rs`): the
  entries of `files`, `files_sharing`, `sharebymail` and `comments` of the
  last year. They keep Nextcloud's `activity_id`, and Enoiko's own ids
  start ten million above the highest one, so the order holds and a client
  that remembers the last entry it saw goes on from there. Kinds Enoiko does
  not record itself come over too and render as measured: uploads and
  downloads through a public link, favourites, a share passed on by its
  recipient, left by its recipient, or sent by mail.
* Names of accounts and groups that are not in Enoiko, and mail
  addresses, stand in `actor_name` and `subject_name` (layer schema step
  108). An item that no longer exists gets an id of its own in
  `storage.nextcloud_object_ids`, so its entries stay together.
* Entries on files of an account that is not imported yet wait for the
  `shares` step. Those on calendars, contacts, tags and security are
  counted in the report and left behind: the stream has no such kinds.
* Measured: a move that also renames the item names the item itself as
  `{newfile}`, not the folder it went to. Upstream moves and renames one
  after the other, so the worker joins the two when they follow within a
  second; `link` is URL-encoded.

# Consequences

The capability is advertised only once step 1 lands, so a client never
reads an empty stream as "nothing happened". The queue makes each file
write insert one more small row; the fan-out runs off the user pool.
