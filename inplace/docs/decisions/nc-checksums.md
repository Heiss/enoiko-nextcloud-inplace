---
type: Decision
title: "Checksums are kept with the content they were sent for"
description: OC-Checksum is stored on upload, sent on download and listed as oc:checksums.
tags: [compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T13:28:14Z" }
---

# Context

The desktop client sends `OC-Checksum: SHA1:…` with every upload and
compares it on download. Upstream ignored the header, so the client's check
had nothing to work with.

# Decision

* `inplace.nc_checksums` (layer schema step 214) holds the header per file,
  together with the hash of the content it was sent for. When the content is
  another one, whoever wrote it, the checksum no longer counts, so an old
  checksum is never sent with new bytes. A client's upload without the header
  ends it as well, even one of the same bytes.
* It is sent with `GET` and `HEAD` and listed as `oc:checksums`.
* It is kept as sent, not recalculated: upstream checks content by its own
  hash.

# Differences from Nextcloud

* A copy keeps the checksum, as the bytes are the same. Nextcloud's test
  suite expects that; the reference drops it.
* `X-Hash` and `PATCH` with `X-Recalculate-Hash`, which calculate a checksum
  on demand, are not served: no client asks for them.

Pinned by `test_checksums.py` on both targets.
