---
type: Decision
title: Incoming shares are mounted into the recipient's Nextcloud tree
description: A grant to a user appears under /remote.php/dav/files/<uid>/ at a per-recipient target path; requests below it run against the owner's folder, hrefs are mapped back.
tags: [files, sharing, compatibility, resilience]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-22T03:30:00Z" }
---

# Context

In Nextcloud an item shared with a user is part of that user's file tree.
It sits at a path the recipient chose (`file_target`), and new shares go to
the root under their own name, with " (2)" added on a clash. The desktop
client syncs it like any other folder.

Upstream Enoiko shows shared items only in its web UI. In the Nextcloud
tree they are missing. The importer thread pointed a real desktop client
(nextcloudcmd) at an imported account. The client then **deleted its
local copies of every folder shared with that account**. The owner's data
survived, but a migration that should go unnoticed instead removes files
from the recipient's machine. This is a resilience bug, not just a
compatibility gap.

# Measured on the 35.0.4 reference

| request by the recipient | answer |
|---|---|
| `PROPFIND` on the parent | the mount is listed with the owner's `oc:fileid` and `oc:owner-id`, `nc:mount-type` `shared`, `nc:is-mount-root` `true`, `S` in `oc:permissions`, and the owner's ETag |
| name clash with the recipient's own item | the mount becomes `Name (2)` |
| `MOVE` of the mount root | only the recipient's target changes; it may move into a subfolder |
| `PUT` / `MKCOL` / `DELETE` below the mount | changes the owner's folder |
| `MOVE`/`COPY` across the mount boundary | works as a cross-storage copy, or a copy followed by a delete |
| `DELETE` of the mount root | the share to this recipient is removed; **the owner's data is untouched** |

# Decision

* **Target paths.** Targets are stored in `inplace.nc_share_targets`, one
  row per recipient and resource (`target` NULL means hidden by the
  recipient). The importer fills the table from Nextcloud, and the layer
  writes it for new grants and renames. A grant with no row is placed in
  the root under its name, with " (n)" on a clash, the first time the
  recipient lists the parent.
* **Requests below a mount** are served by upstream's own handlers. The
  session's chroot is swapped for the shared folder and the path for the
  remainder, so the authorization engine checks the recipient's grant as
  it does on every other path. Hrefs, and the `Destination` of a MOVE or
  COPY inside the same mount, are mapped between the two path spaces.
  A transfer that crosses a mount boundary is run by the layer
  (`src/inplace/mount_transfer.rs`): each side is resolved in its own chroot,
  then upstream's by-id move, rename and copy services run, so the grant is
  checked on both ends. A MOVE is a real move into the owner's drive, not a
  copy plus a delete: the file keeps its id, versions and tags.
* **The mount root itself** is never forwarded for `DELETE` or `MOVE`.
  `DELETE` revokes the recipient's grant, or hides it for a group share,
  and `MOVE` rewrites the target. A bug here must not be able to reach the
  owner's data, so these two arms are written and tested first.
* **ETags.** A parent's ETag must change when content inside a mount below
  it changes, or the desktop client never looks inside. A listing
  therefore folds the ETags of the mounts it contains into the parent's
  ETag.

# Where step 1 deliberately differs from the reference

* `DELETE` of a mount root **hides** the mount for the recipient
  (`target` NULL) instead of revoking the grant. The recipient's view
  matches Nextcloud. The owner still lists the share, and the operation
  cannot take away more than this recipient's view.
* ETag folding (step 3 below) landed together with step 1: the desktop client
  would otherwise never notice a change inside a share. Enoiko's folder
  ETags move asynchronously (upstream's tree-ETag queue, about a second),
  and so does a fold built on them.
* Transfers across a mount boundary work as on the reference, measured
  with an editable and a read-only share: into and out of an editable share
  works, the item belongs to the share's owner afterwards, and a read-only
  share refuses MOVE in, COPY in and MOVE out with 403, while COPY out
  works. Replacing a mount root itself by a transfer is refused (403).
* Chunked uploads (`/remote.php/dav/uploads/`) whose final `MOVE` lands
  inside a mount are written in the shared folder, authorized against the
  caller's grant; into a read-only share the `MOVE` is refused (403), as on
  the reference. The early quota check while chunks arrive still counts
  the uploader's own drive, not the owner's; the write itself is checked
  against the destination drive.
* Group shares are mounted for every member, nested groups included. A
  node reached through several grants is one mount with the strongest
  role, as Nextcloud merges a user share and a group share of the same
  node. Placement and hiding are per member: `nc_share_targets` is keyed
  by recipient, and the importer writes one row per member.

Pinned by `inplace/tests/nc-compat/test_share_mounts.py`, which passes
against the reference and against Enoiko.

# Order of work

1. Mount listing (PROPFIND of a parent), read access below a mount, and the
   safe DELETE and MOVE of a mount root.
2. Writes below a mount, with hrefs and Destination mapping inside the
   mount.
3. Transfers across a mount boundary, and ETag folding for parents that
   contain mounts.
4. `shared_with_me` in the OCS share API, reading the same targets. Done:
   each mount is listed at its target, owned by the sharer, as a user or
   group share.
