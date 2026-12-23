---
type: Decision
title: A folder's Readme.md stands above its listing
description: nc:rich-workspace on folders and the workspace calls of Nextcloud's Text app.
tags: [compatibility, files]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T11:00:00Z" }
---

# Context

In Nextcloud the text of a `Readme.md` stands above the listing of its
folder, on the web and in the apps. Enoiko answered the properties empty and
404 on the calls, so on a phone the descriptions were gone.

Measured on 35.0.4:

* PROPFIND answers `nc:rich-workspace` (the whole text) and
  `nc:rich-workspace-file` (the file's number) on folders, and both again as
  `…-flat`; only when asked by name.
* `Readme.md`, `README.md`, `readme.md` and `.Readme.md` count, the first of
  them wins, and case matters. An account in French has `Lisez-moi.md` too.
* `GET ocs/v2.php/apps/text/workspace?path=` names the file and the folder's
  permissions; without a file it is a 404 that still has the permissions.
* `POST …/workspace/direct` answers a link to the editor and makes an empty
  `Readme.md` where there is none.

# Decision

* `src/inplace/rich_workspace.rs` fills the two properties in when they are
  asked for, one query for each page of a listing, and serves both calls. The editor
  is the one of [direct editing](nc-direct-editing.md).
* The text is read through the service that checks the caller's grant.

# Differences from Nextcloud

* A listing carries at most 256 KiB of a text. Nextcloud sends all of it
  again with every listing.
* Characters XML cannot carry are left out of it. Nextcloud's answer to such
  a folder cannot be parsed.
* `Lisez-moi.md` does not count.
* Enoiko's own web page does not show the text.
