---
type: Decision
title: Nextcloud display names live in a layer table
description: inplace.nc_profiles keeps a migrated account's display name; OCS cloud/user, the DAV principal and oc:owner-display-name answer it, falling back to the uid.
tags: [accounts, ocs, compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-21T03:40:00Z" }
sources:
  - id: profile
    resource: ../../../src/inplace/nc_profile.rs
    title: Display names
  - id: ocs
    resource: ../../../src/inplace/ocs_user.rs
    title: OCS cloud/user
---

# Context

Nextcloud accounts have a display name besides the uid, and clients show
it (account switcher, file owner, calendar principal). Enoiko has no
display names. OCS `cloud/user` also answered five keys where Nextcloud
answers about forty.

# Decision

* **`inplace.nc_profiles`** (layer migrator step 3) holds the display name
  per migrated account; the importer writes it. No row: the uid is shown,
  which is Nextcloud's own fallback. Not an upstream column, because
  upstream has no such concept and the layer must stay a separate overlay
  ([overlay decision](overlay-on-upstream.md)).
* The Nextcloud auth middleware warms a cache keyed by the lowercased uid
  (one seam line), so upstream's synchronous PROPFIND writer reads
  `oc:owner-display-name` from it without a query.
* **`cloud/user` wraps upstream's handler**: upstream's `id` and
  drive-marker logic stay authoritative; the layer adds Nextcloud's keys
  with the values of an account that never filled in its profile, login
  timestamps from `auth.users`, Nextcloud's two-decimal `relative`, and the
  display name on the home drive.

# Consequences

Changing a display name has no UI yet (Enoiko has none); it changes with
the importer's delta run, and takes effect within the cache TTL (one to two
minutes).
