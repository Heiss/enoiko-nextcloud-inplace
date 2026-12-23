---
type: Decision
title: Deleted folders open, and give back one thing at a time
description: The Nextcloud trash bin shows what is in a deleted folder, serves deleted files, and restores or deletes a single one, on top of upstream's trash of whole items.
tags: [files, webdav]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T15:10:00Z" }
---

# Context

Upstream's trash is a flat list. A deleted folder is one item, which comes
back or goes as a whole, and that is how the Nextcloud door showed it: opening
the folder answered 405, restoring a file from it 500, and no deleted file
could be read. Nextcloud's apps open a deleted folder like any other, so a
single file deleted along with its folder could not be rescued from there.
Found by Nextcloud's own suites.

# Decision

* `PROPFIND`, `GET` and `HEAD` work on trash items and on everything inside a
  deleted folder, with the properties measured on the reference.
* `MOVE` to `restore/` and `DELETE` work on one thing inside a deleted folder.
  It is made a trash item of its own first and then handed to upstream's trash
  service, which knows about quota, content references and hooks. If the
  service refuses, it is put back where it was.
* Such a thing is restored to the root, as on Nextcloud, and named
  `name (restored).ext` where the name is taken. Nothing live is replaced.
* Who sees what is upstream's question: only what is in an item of the
  caller's own trash can be reached.

# Consequences

Pinned by `test_trash_folders.py`. Not like Nextcloud:

* restoring a *whole* item whose name is taken again answers 412, as upstream
  decided and its own tests pin; Nextcloud restores it beside the live one;
* a file that was deleted by itself before its folder is not listed until the
  folder is back.
