---
type: Log Entry
title: WebDAV SEARCH and the capability keys the apps read
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-22T23:45:00Z" }
---

* **Decision** (draft): [DAV search](../decisions/nc-dav-search.md), basicsearch at `/remote.php/dav/` for the apps' media tab, search, recently modified and favourites. `test_dav_search.py` passes on both targets.
* Capabilities: `notifications.push` (devices, object-data, delete) and the OCS endpoints served, so the phone apps register for push; Nextcloud's theming keys (`primaryColor`, `background-text`, …) derived from the instance colours; `files.chunked_upload.max_parallel_count` 5, with parallel chunk assembly tested. `test_client_capabilities.py` passes on both targets.
