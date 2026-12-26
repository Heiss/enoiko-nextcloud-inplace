---
type: Decision
title: The OCS share API is a front over upstream's share links
description: files_sharing/api/v1/shares answered by the layer in Nextcloud's shape over ShareService; public links first; label, note and hide-download in a layer table.
tags: [sharing, compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-21T23:10:00Z" }
---

# Context

Every Nextcloud client's share sheet uses the OCS share API
(`/ocs/v{1,2}.php/apps/files_sharing/api/v1/shares`). Upstream Enoiko has
public links under `/api/shares` (`ShareService`, keyed by item UUID) and
user shares as role grants under `/api/grants`, but no OCS share API.

# Decision

`src/inplace/shares.rs` answers the OCS share API in Nextcloud's shape:

* Items are addressed by their path in the session's tree. The answer
  carries Nextcloud's fields, with item ids being Nextcloud file ids.
* Creating, changing and deleting a link goes through `ShareService`,
  which authorizes it (`Permission::Share` on the item, ownership of the
  link).
* `label`, `note` and `hideDownload`, which upstream does not store, are
  kept in `inplace.nc_share_meta` (layer schema step 5), so an edit is
  never silently dropped. The row goes with the link.
* A share's `id` is a number, as on Nextcloud: clients parse it as an
  integer (the Android library's `remoteId` is a `long`). Shares here are
  UUIDs of several tables, so `inplace.nc_share_ids` (layer schema step
  32, `src/inplace/share_numbers.rs`) hands each one a number on first
  sight; a layer on the share routes rewrites the answers and the routes
  take the number or the UUID. Federated offers send the same number as
  `providerId`. An imported share keeps its Nextcloud number
  ([importer](importer-shares-last.md)).
* The password hash is not sent. A placeholder says that a password is
  set.
* OCS v1 answers `statuscode` 100 inside HTTP 200; v2 uses the HTTP status.
* Policy: `sharing` area, read to list, write to change, as upstream's
  `/api/shares` and `/api/grants` declare.

User shares (`shareType=0`) are upstream's role grants. They are created,
changed and revoked through upstream's grant handlers
(`create_grant`, `set_role`, `revoke_grant`), so drive policies, the
external-sharing rules, the recipient's notification and the audit lines
are upstream's. The recipient is looked up with upstream's profile
visibility rules (`expose_system_users`), and an unknown or invisible
user is "not found", as Nextcloud answers. Nextcloud's permission bits
map to the smallest role that covers them:

* any of update or delete → editor;
* create alone → contributor;
* otherwise → viewer.

The role is what Enoiko's own pages show. What the share allows is kept to the
bit beside it since [nc-share-rights](nc-share-rights.md).

Resharing and links that take uploads:
[decision](nc-resharing-and-link-uploads.md). Group shares are refused with OCS 400.
`shared_with_me` answers an empty list, because items shared with a user
do not appear in that user's Nextcloud file tree yet. That is a design
question of its own.

Known limits: an expiry date can be set and changed but not removed,
because `UpdateShareDto` has no way to clear it.

* Share attributes (`attributes`) are kept per share and answered as
  given (scope, key, value in that order). `permissions`/`download` false
  makes a share view-only: no `COPY` below it, no `GET` when
  `shareapi_allow_view_without_download` is "no", and resharing cannot
  drop it (the reshare gets `download` false and `hide_download`), as
  measured on the reference (`share_attributes.rs`).
* A public link that forbids downloading (that list) or hides it
  (`hideDownload`) can still be looked at: `public.php/dav` serves it, even
  with `shareapi_allow_view_without_download` "no", as on the reference.
  `/s/{token}/download` answers 403 `"Share has no download permission"` or
  404 (after the password page), its PROPFIND carries
  `nc:share-attributes` and `nc:hide-download`, and Enoiko's page of the
  link offers no download button (`download` in `/api/public-link/{token}`).
  Enoiko's own content addresses keep serving it, because the page shows
  the file through them, as Nextcloud's page does through DAV.

# Consequences

`sharing.list` matches. `sharing.public-link` needs `sharing:rw`, which
app passwords do not carry upstream. That is the person's call, so it is
asked separately. The round trip is pinned by `test_shares.py`.

Update: the capabilities answer advertises `files_sharing` (API on, public links on, user/group/federation explicitly off) since `src/inplace/capabilities.rs`.
