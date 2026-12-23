---
type: Decision
title: Download limits of public links over files_downloadlimit
description: Nextcloud's download-limit API mapped onto Enoiko's per-link download cap.
tags: [sharing, compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-22T15:10:00Z" }
---

# Context

The share sheets of the web UI and the mobile apps offer "Limit downloads"
on a public link when the `downloadlimit` capability is on. Enoiko already
caps a link's downloads (`storage.shares.max_downloads`, upstream), but
the Nextcloud API for it answered 404.

Measured on the reference (35.0.4, files_downloadlimit 5.3.0):

* `GET /ocs/v2.php/apps/files_downloadlimit/api/v1/{token}/limit` is
  `{limit, count}`, both `null` without a limit.
* `PUT` with `limit=n` sets it and starts the count at 0; `n < 1` or not a
  number is 400. `DELETE` removes the limit. Someone else's or an unknown
  token is 404 "Unknown share".
* Each download of the file counts; when the count reaches the limit the
  link is deleted.
* Capability: `downloadlimit = {enabled: true, default-limit: -1}`.

# Decision

* The API is a thin layer over the share service: `get_shared_link` and
  `update_shared_link` check the link is the caller's; a refusal is the
  same 404 as an unknown token. A new limit resets upstream's count, as
  on Nextcloud.
* When the limit is reached, upstream refuses further downloads and keeps
  the link; Nextcloud deletes it. For a visitor both end the same way; the
  owner still sees the link in the list. Left as upstream does it.
* Enoiko's share dialog sets a limit while creating a link. A button in the
  list of links now changes or removes it later, as Nextcloud's sidebar does.

# Consequences

Pinned by `test_download_limit.py` on both targets.
