---
type: Decision
title: Comments on files in the layer, as Nextcloud's comments app
description: /remote.php/dav/comments, oc:comments-* props and mention notifications, as measured.
tags: [files, compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-22T17:20:00Z" }
---

# Context

The files sidebar of the web UI and the apps' details view show and write
comments on files and folders through `/remote.php/dav/comments/files/<fileid>`
and read `oc:comments-count`, `oc:comments-unread`, `oc:comments-href` in
PROPFIND. Upstream has no comments, so comments made on Nextcloud would
vanish with the move.

Measured on the reference (35.0.4):

* `POST` JSON `{actorType: users, verb, message}`: 201 with
  `Content-Location`; no verb 400; over 1000 characters 400; not JSON 415;
  an empty message is a comment.
* `REPORT oc:filter-comments` (`limit`, `offset`, `datetime`) and
  `PROPFIND` at depth 1 list comments newest first, with `isUnread`,
  `actorDisplayName` and `mentions` (`@uid`, `@"uid with spaces"`).
* `PROPPATCH oc:message` and `DELETE`: the author only; others get 403
  "Only authors are allowed to edit their comment." The author has read
  what they wrote.
* `PROPPATCH oc:readMarker` on the collection marks the caller's reading,
  which `comments-unread` counts from.
* No access to the file: 404 for every method.
* A mentioned account gets a notification (`app: comments`, subject
  `{user} mentioned you in a comment on "{file}"`, message with
  `{mention-userN}`), shown once it can see the file.

# Decision

* `src/inplace/dav/comments.rs` serves the endpoint over
  `inplace.nc_comments` and `inplace.nc_comment_read_markers` (layer
  schema step 17), with access decided by upstream's file and folder
  permission checks (`find_object`). A deleted author's comments stay
  under their uid as `deleted_users`, as on Nextcloud.
* The `oc:comments-*` props are added to the files tree's PROPFIND answers
  when asked for (`tag_props`), one query per page.
* Mentions notify every named account; the notifications list shows one
  only while its account can see the item.
* `files.comments` capability on.
* Not done: replies (`parentId`), reactions, and activity entries for
  comments. The apps neither write nor need them for files. Enoiko's own
  web UI has no comments view yet, and its bell shows a mention with the
  generic template.

# Consequences

Pinned by `test_comments.py` on both targets and unit tests in
`src/inplace/dav/comments.rs` and `src/inplace/notifications.rs`. The
importer carries `oc_comments` and `oc_comments_read_markers` over into
the two tables (`src/inplace/import/comments.rs`): comments under
their old ids, which the activity stream names, with the
account whose file they are on, whoever wrote them; until an author's
account is imported too, they show as a deleted account's. Read marks on
files of others come with the `shares` step. Replies come over as plain
comments; reactions are counted in the report and left behind.
