---
type: Decision
title: Direct editing of text files from the apps, with a plain editor page
description: The directEditing API as measured, and a one-file editing session behind a one-time link.
tags: [compatibility, security, resilience]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-22T21:00:00Z" }
---

# Context

The Android and iOS apps show "edit" on a text file only when the
`files.directEditing` capability is present; they then ask the server
for a link and load it in a web view. Upstream had neither, so the apps
could only download text files and hand them to another app.

Measured on the reference (35.0.4):

* `GET ocs/v2.php/apps/files/api/v1/directEditing` lists the editor
  `text` (Nextcloud Text, 24 mime types) and the creator `textdocument`
  (`md`); `templates/text/textdocument` answers the one template `empty`.
* `POST …/open` (`path` or `fileId`, `editorId`) and `POST …/create`
  (`path`, `editorId`, `creatorId`) answer `{url}`:
  `/apps/files/directEditing/` plus 64 letters and digits. An unknown
  path is 403 `Failed to open file: /{uid}/files{path}`; an existing one
  on create is 403 `Failed to create file: File already exists`.
* The link loads the editor once; a second load is 404.
* The page tells the app `loading`, `loaded` and `close` through
  `window.DirectEditingMobileInterface` (Android) or the
  `webkit.messageHandlers.DirectEditingMobileInterface` handler (iOS).

# Decision

* `src/inplace/direct_editing.rs` serves the API and the capability in
  that shape. Paths are resolved through the account's own WebDAV view
  (share mounts included), numbers through the Nextcloud id table.
* **A one-file session behind the link.** The link is good for ten
  minutes and for one load. Loading it starts a session bound to that
  account and that file: the page reads and writes
  `/apps/files/directEditing/session/content` with the session key in a
  header, nothing else. Sessions end after an hour unused, at most twelve
  hours after they start, and are kept per server process. The page
  carries a strict content security policy (nonce'd script and style,
  connections to its own origin only).
* **Opening needs `files:rw`**, like writing over WebDAV, because the
  session writes with the account's own permissions on that file; an app
  password limited to reading cannot open the editor.
* **No lost writes.** Every save names the content it started from
  (`If-Match`, the content hash) and goes through the upload service's
  compare-and-swap; a change made elsewhere meanwhile answers 412 and the
  page asks to reopen instead of overwriting. A save without `If-Match`
  is refused (428).
* The page is a plain text editor with autosave, light and dark.

# Differences that stay

* No rich text and no live collaboration in the editor; Markdown is
  edited as text. Enoiko's collaborative Markdown editor needs a signed-in
  browser session, which the app's web view does not have.
* No "share" button in the editor (`share` message to the app).
* Several server instances behind one name need sticky sessions for the
  editing session, as for pending login flows.
