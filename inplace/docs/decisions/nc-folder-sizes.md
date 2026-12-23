---
type: Decision
title: "Folders have their real size"
description: oc:size and the d:quota properties of folders, added up once per change.
tags: [compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T13:28:14Z" }
---

# Context

Upstream says `0` for `oc:size` of every folder and gives each folder the
space its whole account uses. Nextcloud gives the bytes below the folder,
which the apps show beside its name, and `-3` for the space left where nothing limits it.

# Decision

`src/inplace/dav/folder_sizes.rs` puts the sizes into listings that ask for
them. Adding up a whole tree for every listing would be too slow with
hundreds of thousands of files, so a size is remembered together with the
folder's `tree_modified_at`, which upstream moves with every change below
it. After a change only the folders on the way to it are added up again, one
query per level.

# Alternatives

* **A size column kept by triggers**: every upload would then write to all
  folders above it, which upstream took care to avoid.
* **Adding up every time**: a listing of the root would read all files.

# Consequences

* A size can lag behind a change as long as the folder's ETag does,
  normally below a second.
* The first listing after a start adds up everything below it.
* Search results still say `0` for folders ([decision](nc-dav-search.md)).

Pinned by `test_files_like_nextcloud.py` on both targets.
