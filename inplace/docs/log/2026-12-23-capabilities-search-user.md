---
type: Log Entry
title: Capability keys for SEARCH sorting and the account's locale
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-23T01:20:00Z" }
---

* Capabilities: `dav.search_supports_upload_time` and `search_supports_last_activity` now that SEARCH sorts on both ([DAV search](../decisions/nc-dav-search.md)); creation time stays unadvertised, as it is not stored. `core.user` with Nextcloud's answer for an account without language, locale or time zone, and an empty `files.file_conversions`. The remaining differences are listed in `known_gaps.toml` (`core.capabilities`).
