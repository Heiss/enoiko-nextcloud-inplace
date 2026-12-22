---
type: Decision
title: File reminders end in an Enoiko notification that Nextcloud clients read too
description: The files_reminders API over inplace.nc_reminders, a background loop that sends what is due, and a Nextcloud notification list with real entries.
tags: [files, notifications, compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-22T07:00:00Z" }
---

# Context

Nextcloud lets an account set a date on a file or folder and notifies it
then (app `files_reminders`). Upstream Enoiko has nothing like it. It has
notifications, but answered Nextcloud's notification list with `[]`
always, so the desktop and mobile clients showed none of them.

# Decision

* `src/inplace/reminders.rs` serves
  `/ocs/v{1,2}.php/apps/files_reminders/api/v1/{fileId}` over
  `inplace.nc_reminders` (layer schema step 104), which goes with its file,
  folder or account.
* A loop started from `main.rs` looks every 30 seconds for reminders that
  are due and turns each into an ordinary Enoiko notification of kind
  `file_reminder`. It has its own loop because upstream's job scheduler
  runs one job at a time, and a reminder must not wait for hours of
  maintenance. The row is locked while it is sent and deleted afterwards:
  two servers do not send it twice, and a crash sends it again rather than
  never.
* Access is asked again when it is due. Who lost access to the file, or
  put it in the trash, gets nothing, so a name does not leak.
* `src/inplace/notifications.rs` gives the Nextcloud clients the caller's
  unread notifications that have a Nextcloud wording: reminders and new
  shares. Dismissing one marks it read, so it stays in Enoiko's own
  history. Clients want numbers for ids; `inplace.nc_notification_ids`
  has them.

Answers were measured on the 35.0.4 reference and are pinned by
`inplace/tests/nc-compat/test_reminders.py`, which passes against both.

# Where Enoiko differs on purpose

* Setting a new date on a file that has a reminder: Nextcloud 35.0.4
  answers 200 and keeps the old date. Enoiko takes the new one. Being
  reminded on the wrong day is no behaviour a client can rely on.
* The notification links to Enoiko's page for the file, not to
  `/f/<id>`, which Enoiko does not serve yet.

# Not yet

* Enoiko's web interface shows a reminder but has no way to set one.
* `nc:reminder-due-date` in the files PROPFIND. Only Nextcloud's own web
  interface asks for it.
