---
type: Decision
title: Trash items carry Nextcloud's names
description: Trash hrefs are <name>.d<deletion-seconds> unless two items collide; the UUID form stays valid, so a stale href never resolves to another item.
tags: [trash, webdav, compatibility, resilience]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-21T03:10:00Z" }
sources:
  - id: code
    resource: ../../../src/inplace/trash.rs
    title: Trash names and sizes
---

# Context

Nextcloud lists trash items as `trash/<name>.d<epoch seconds>`, and its
clients show and address them by that segment. Upstream used the item's
UUID and reported size 0. A trash href is also the target of a permanent
DELETE, so a name that could later point at a different item would destroy
data — and resilience is never traded.

# Decision

* The segment is `<name>.d<deletion second>` when no other item in the
  user's trash has the same name and second; otherwise the UUID. Deletion
  seconds only grow, so an issued `<name>.d<ts>` cannot be taken over by a
  later item; and because ambiguous pairs get no name form at all, no
  ordering rule is needed that a purge could shift.
* Requests resolve the segment against the user's current trash with the
  same function the listing uses; the UUID form is always accepted.
* Sizes are the stored file sizes; trashed folders report 0, like live ones.

# Consequences

Restore and delete by name cost one trash listing per request. Two files of
the same name deleted in the same second show as UUIDs, which Nextcloud
cannot produce (it renames on collision); clients still act on them.
