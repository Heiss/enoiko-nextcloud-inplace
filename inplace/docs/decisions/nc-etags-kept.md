---
type: Decision
title: Unchanged files keep the ETag they had in Nextcloud
description: Why the importer records Nextcloud's file ETags and how the Nextcloud surface answers with them, so desktop clients do not download everything again.
tags: [importer, migration, webdav, sync]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-22T03:30:00Z" }
---

# Context

A desktop client downloads every file whose ETag is not the one in its
journal. Enoiko computes ETags from content and date, Nextcloud draws them at
random. Measured with `nextcloudcmd` 3.11 and the importer suite's data,
switching a synced folder from Nextcloud to an import without the old ETags:
every one of the account's 23 files was downloaded again. With them: none.

# Decision

The importer records Nextcloud's ETag of each file next to the one Enoiko
computes for the same content and date (`inplace.nc_file_etags`). The
Nextcloud surface sends the recorded one, and compares `If-Match` and
`If-None-Match` with it, while the computed one is unchanged. After any change
the two no longer match and Enoiko's own is sent. `src/inplace/nc_etags.rs`
does this in one place; upstream's handlers pass their files through it.

If the table cannot be read, Enoiko's own ETags are sent: clients then
download more, but never miss a change.

Folders get none. A changed folder ETag makes a client list the folder once
and download nothing.

# Consequences

* One lookup by primary key per listing page and per single-file request.
* `/webdav/` and the REST API keep Enoiko's ETags; no Nextcloud client
  remembers those.
* Calendar objects and contacts are fetched once again after the switch.

# Rejected alternatives

* **Changing how Enoiko computes ETags** — upstream has one formula for all
  surfaces and relies on it.
* **Answering with checksums** — clients only compare those on a conflict.
