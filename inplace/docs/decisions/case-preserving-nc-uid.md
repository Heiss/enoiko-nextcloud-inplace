---
type: Decision
title: Nextcloud uids keep their case in a layer table
description: Mixed-case Nextcloud uids are stored per migrated account in inplace.nc_uids and echoed on the Nextcloud surface; Enoiko usernames stay lowercase.
tags: [accounts, compatibility, roadmap-1]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-21T01:30:00Z" }
sources:
  - id: lowercase
    resource: ../../../docs/plan/username-lowercase.md
    title: Upstream plan — case-insensitive usernames (lowercase on ingest)
  - id: code
    resource: ../../../src/inplace/nc_uid.rs
    title: The uid lookup on the Nextcloud surface
---

# Context

Nextcloud keeps a uid exactly as it was created (`Alice`). A client stores
the `id` from OCS `cloud/user`, builds every DAV path from it
(`/remote.php/dav/files/Alice/…`) and compares the hrefs it gets back with
it. Upstream Enoiko stores every username lowercase and refuses to boot
with a mixed-case one[^lowercase]; its Nextcloud surface echoed the
lowercased login, so a migrated `Alice` got `alice` back everywhere.
Most real Nextcloud installations have such accounts.

# Decision

* Enoiko's `username` stays canonical lowercase. Login stays
  case-insensitive, as it already is in Nextcloud.
* The uid as Nextcloud spelled it lives in **`inplace.nc_uids`**
  (`user_id → nc_uid`), one row per migrated account. The importer
  (roadmap item 3) is its only production writer; the compat suite's
  `occ_shim.py` writes it the same way for the fixture `Alice`.
* The Nextcloud Basic-auth middleware resolves that uid after
  authentication and uses it as `NcSession::raw_username`, so OCS `id`,
  hrefs, upload and trashbin paths all carry `Alice`[^code]. No row means
  the uid is the username, which is exactly upstream's behaviour.
* The URL `{user}` consistency check compares without case, like
  Nextcloud's own login lookup.
* A row whose uid differs from the username in more than ASCII case is
  ignored with a warning: Basic auth resolves by username, so such a uid
  could not be reached through this surface. Uids with characters Enoiko
  usernames reject (space, `@`) are the importer's problem to map.

# Rejected

* **Make Enoiko case-preserving.** Reverses an upstream design
  (`validate_username`, boot check, migration CLI) across many files; every
  upstream merge would conflict there.
* **Echo whatever spelling the client logged in with.** Passes the suite
  but is not what Nextcloud does: a client logging in as `ALICE` gets
  `Alice` from Nextcloud.
* **A column on `auth.users`.** An upstream table; a layer table with a
  foreign key gives the same lookup without touching it.

# Consequences

* The table is created by the layer's own migrator (`src/inplace/schema.rs`,
  ledger `inplace.migrations`), not by a file in upstream's `migrations/`:
  upstream pins its newest migration version in tests, so a layer file there
  would conflict with every later upstream migration.
* One indexed lookup per authenticated Nextcloud request, cached for 60 s
  per account; an importer write takes effect within a minute.
* Display names are separate: `oc:owner-display-name` and OCS
  `display-name` still show the username, tracked under roadmap item 5.
