---
type: Decision
title: The Notes API serves notes as plain files
description: Notes API v1 in the layer; a note is a file in the notes folder, its id the Nextcloud file id; writes go through the Nextcloud WebDAV handler.
tags: [notes, compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-21T22:15:00Z" }
---

# Context

Notes for Android, Notes for iOS and the desktop Notes apps sync through
the Notes app's API v1 (`/index.php/apps/notes/api/v1/`), not WebDAV.
Upstream Enoiko has no Notes app. In Nextcloud a note is nothing but a
file: `<title>.md` (or `.txt`) in the user's `Notes/` folder, a subfolder
path is the category, the note id is the file id, and favourites are the
file's favourite flag.

# Decision

`src/inplace/notes.rs` implements the API (list, fetch, create, update,
delete, settings) on top of upstream's files with no state of its own
except the per-user app settings (`inplace.nc_notes_settings`, layer
schema step 4).

* Reads use upstream's `*_with_perms` services as the caller.
* Writes are handed to upstream's Nextcloud WebDAV handler as `PUT`,
  `MKCOL`, `MOVE` and `DELETE`, so quota, locks, the content store, the
  trash and authorization have one implementation.
* The routes require the `files` area (read for GETs, write otherwise),
  which every app password carries.
* Titles and categories are cleaned of characters a file name cannot hold;
  a clashing title is numbered `Title (2)`, as Nextcloud does. An
  `If-Match` that does not name the current note ETag gets 412.
* A read never creates the notes folder; the first write does.

Alternative considered: a notes table with its own ids. Rejected: a note
edited over WebDAV, the web UI or a synced folder would diverge from the
API's copy, and a migrated Nextcloud's notes are files already.

# Consequences

`notes.list` and `notes.settings` match. The write shapes are pinned by
`test_notes.py`; the reference has no scenario for them yet. The `notes`
block of the capabilities answer, which clients read to pick the API
version, is part of the open `core.capabilities` gap.

Update: the capabilities answer advertises `notes` (API 1.3) since `src/inplace/capabilities.rs`.
