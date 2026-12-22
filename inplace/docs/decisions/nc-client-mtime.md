---
type: Decision
title: X-OC-Mtime follows Nextcloud's lower bound on the Nextcloud surface
description: Uploads through /remote.php/dav accept any mtime after 1970-01-02, integer or decimal, as Nextcloud 35 does; upstream's 2000 floor stays on the REST paths.
tags: [files, compatibility, dates]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-22T01:10:00Z" }
---

# Context

Upstream refuses a client-asserted mtime before 2000-01-01 with 400, and
a CHECK constraint on `storage.files.content_modified_at` enforces the
same floor (`docs/architecture/dates.md`, trust bounds). A desktop client
syncing an old file (a scan, an archive from the 1990s) therefore gets a
sync error on every run. The importer hits the same wall.

Measured on the reference instance (Nextcloud 35.0.4):

| `X-OC-Mtime` | Nextcloud | upstream |
|---|---|---|
| `631152000` (1990) | 201, stored | 400 |
| `86401` | 201 | 400 |
| `86400`, `1`, `0`, `-5` | refused: "must be a valid positive unix timestamp greater than one day" (500) | 400 |
| `abc` | refused (500) | ignored, server clock stored |
| `1767225600.7` | 201, stored as `1767225600` | ignored, server clock stored |
| `4102444800` (2100) | 201 | 400 |

# Decision

On `/remote.php/dav/files/` and the chunked-upload assembly, which share
upstream's one parser (seam in `interfaces/nextcloud/mod.rs`):

* An mtime is accepted when it is after 1970-01-02T00:00:00Z
  (`inplace::files::validate_nc_mtime`).
* Decimal seconds are read and rounded down (`parse_nc_mtime`).
* A value within the first day is refused with 400 and a new audit reason,
  `mtime_within_first_day`. Nextcloud answers 500 for the same input, but
  the client error is the same either way.
* The CHECK constraint is relaxed to the same bound (layer schema step 8).
  It keeps upstream's constraint name and is added `NOT VALID`, because
  every existing row already meets the old, stricter bound. So there is no
  table scan.

Kept from upstream, on purpose:

* **The one-hour future limit.** It stops a broken clock from pinning a
  file to the top of every listing. Nextcloud has no such limit.
* **Ignoring other malformed values.** `abc` is still ignored instead of
  refused.
* **The 2000 floor on REST uploads.** Those uploads are not Nextcloud
  clients.

# Consequences

* Old files sync, and the importer can carry their real mtimes.
* An upstream migration that tightens `files_content_modified_at_floor`
  again would fail on rows from before 2000. That is recorded in the seam
  registry.
* Upstream's Hurl pin `nc_webdav_client_mtime.hurl` D1 now refuses
  `86400` and accepts `946684799` (seam).
