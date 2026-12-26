---
type: Decision
title: Dates in the future are kept on the Nextcloud surface
description: X-OC-Mtime, bulk uploads and d:lastmodified accept a date in the future, as Nextcloud 35 does; upstream's one-hour limit stays on the REST paths.
tags: [files, compatibility, dates]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T18:10:00Z" }
---

# Context

[X-OC-Mtime](nc-client-mtime.md) kept upstream's rule that a date more than an
hour ahead is refused with 400, so that a wrong clock does not pin a file to
the top of every listing. But the client then reports an error for this file on
every run, and it is never uploaded: whoever does not read the messages of the
client has no copy of it. On Nextcloud the same file syncs. Two scenarios of
Nextcloud's own suites failed on it.

Measured on the reference (35.0.4): `X-OC-Mtime` of 2040, 2075, 2100 and 2242
is stored as sent, over PUT and in a bulk upload. Anything later becomes
2446-05-10, the last date its file system knows.

# Decision

`/remote.php/dav` keeps a date in the future as it was sent, up to 2446-05-10,
which takes the place of a later one (`inplace::files::validate_nc_mtime`).

# Consequences

* A file that is dated ahead stays on top of lists by date, as on Nextcloud,
  until somebody changes its date.
* Uploads over upstream's REST API, which the web page uses, keep the limit.
