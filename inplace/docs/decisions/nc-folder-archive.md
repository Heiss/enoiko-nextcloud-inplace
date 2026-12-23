---
type: Decision
title: "A folder can be downloaded as a ZIP file"
description: GET with Accept application/zip on a folder of one's own or behind a link, streamed.
tags: [compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T13:28:14Z" }
---

# Context

`GET` on a folder with `Accept: application/zip` (or `?accept=zip`) gives a
ZIP file; `files` names a part of what is in it. The web page of Nextcloud
and of its public links downloads this way, and so do scripts. Upstream
refused a `GET` on a folder.

# Decision

`src/inplace/dav/archive.rs` lists the folder and fetches each file through
the same WebDAV handlers a client would use, so rights, shares in the tree
and links apply without a second set of checks. The file is written while it
is sent; nothing is collected first. A link whose downloads are used up, or
that hides them, gives none.

# Differences from Nextcloud

* Only ZIP. Nextcloud answers `Accept: application/x-tar` too.

A file that is deleted while the archive is written is left out. Any other
failure ends the download, so that a broken archive is not taken for a whole
one.

Pinned by `test_folder_archive.py` on both targets.
