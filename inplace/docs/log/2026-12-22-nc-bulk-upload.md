---
type: Log Entry
title: Bulk upload for the desktop client
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-22T22:30:00Z" }
---

* **Decision** (draft): [bulk upload](../decisions/nc-bulk-upload.md), `POST /remote.php/dav/bulk` and `dav.bulkupload: "1.0"`; each part hash-checked, then written through the Nextcloud WebDAV handler. `test_bulk_upload.py` passes on both targets.
