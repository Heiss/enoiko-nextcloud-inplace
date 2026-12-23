---
type: Decision
title: "Smaller answers of the files tree"
description: Dates set afterwards, favourites per folder, refused names, incomplete uploads and share marks.
tags: [compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T13:28:14Z" }
---

# Context

Nextcloud's own Behat suites, run against Enoiko
([decision](compat-test-strategy.md)), showed answers of the files tree that
the comparison with golden answers had not covered. Each was measured on the
reference before it was changed.

# Decision

* **`d:lastmodified`** in a `PROPPATCH` sets the date of a file or folder.
  Clients use it to give a date to what is uploaded already.
* **Favourites** (`oc:filter-files`) are those in and below the folder that
  was asked, 404 without the folder and 415 for a file. Upstream listed the
  whole drive.
* **Names** that Nextcloud's default settings refuse are refused with its
  reason: longer than 250 bytes, control characters, a backslash,
  `.htaccess`, `.part` and `.filepart`. The capabilities announce the same.
  A file that has such a name from elsewhere can still be saved.
* **Moving something onto the folder it is in** is 403.
* **An upload in parts** becomes a file only when the parts add up to
  `OC-Total-Length`. Upstream made a file of what was there, so a lost part
  went unnoticed.
* **`oc:share-types` and `nc:sharees`** name the shares of an item, by which
  the apps mark it. The owner is told of all of them, anyone else of those
  with them and those they made.

# Left out

* `nc:creation_time` cannot be set: upstream takes it from the content.
* `nc:metadata-*` cannot be set by a client: the pairs of live photos are
  found by the server ([decision](nc-photo-facts.md)).
* Tags for groups (`oc:groups`), and tags only some may assign by group.

Pinned by `test_files_like_nextcloud.py` on both targets.
