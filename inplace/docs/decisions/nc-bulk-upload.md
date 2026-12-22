---
type: Decision
title: Bulk upload of small files in one request
description: POST /remote.php/dav/bulk as dav.bulkupload 1.0; each part written through the Nextcloud WebDAV handler.
tags: [compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-22T22:30:00Z" }
---

# Context

The desktop client sends small files in batches to
`POST /remote.php/dav/bulk` when the capabilities carry
`dav.bulkupload: "1.0"`; without it every small file costs one PUT and
an initial sync of many small files is slow. Upstream had neither.

Measured on the reference (35.0.4):

* The body is `multipart/related` with a boundary. Each part has
  `X-File-Path` (relative to the caller's files), `Content-Length`
  (required), a hash (`X-File-MD5`, or `OC-Checksum: <ALG>:<hex>` with
  MD5, SHA1 or SHA256) and optionally `X-File-Mtime`.
* The answer is a JSON object keyed by path: `{error: false, etag,
  fileid, permissions}` per written file, `{error: true, message}` per
  refused one. `fileid` is the `oc:id` form, `permissions` the
  `oc:permissions` string.
* A missing parent folder fails that file only; no folder is created.
* A part whose hash does not match stops the request with 400; the
  files before it are written and reported, it and those after it not.
* `X-File-Mtime` sets the file's modification time.

# Decision

Serve `POST /remote.php/dav/bulk` in `src/inplace/bulk_upload.rs` and
advertise `dav.bulkupload: "1.0"`. Each verified part is written by a
PUT through `files::own_dav`, the Nextcloud WebDAV handler, so quota,
locks, versions, shares mounted into the tree and the mtime bounds are
the same as for a single upload; its answer fields come from a
PROPFIND through the same handler. The route needs the Files scope
read-write and sits behind the same Basic/app-password middleware as
the rest of `/remote.php/dav`. The body is limited to 256 MiB; the
client only batches small files.

The hash is checked before the file is written, so a corrupt part
never lands; this is the resilience axis and matches the reference.

# Consequences

* The reference answers with `Content-Type: text/html` around the JSON;
  the layer says `application/json`. The client parses the body either
  way.
* `test_bulk_upload.py` pins success, the missing-parent error, the
  SHA1 `OC-Checksum`, the mtime and the 400 on a bad hash, on both
  targets.
