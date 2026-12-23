---
type: Log Entry
title: Resharers see a file's shares, the home folder is not shared, hrefs keep parentheses
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-23T16:20:00Z" }
---

* **Fix**: someone who received a file with the right to share it sees every
  share of it (`GET shares/{id}`, `reshares=true&path=…`, links included,
  not the share with themselves), but changing or deleting one of them is
  refused with Nextcloud's 403 messages ("You are not allowed to edit
  incoming shares", "Could not delete share"), audit event
  `nc_share.rejected`. Before, all three answered 404.
* **Fix**: `POST shares` with an empty path or `/` answers 403 "You cannot
  share your home folder." as Nextcloud does.
* **Fix**: WebDAV hrefs encode path segments as Nextcloud does: `(`, `)`,
  `:` and `@` stay, so `/foo (2)/` is `/foo%20(2)/` (new seam in
  `nc_href_into`, `inplace::dav::delegate::encode_segment`).
* Pinned in `test_share_visibility.py` and `test_shares.py`, all against the
  reference too. Found with Nextcloud's Behat sharing suite.
* **Fix**: a write into a share counts against the owner's quota, not the
  recipient's (seam in the PUT of `/remote.php/dav`,
  `share_mounts::quota_owner`).
* **Fix**: the four typed sharing switches are stored and read as Nextcloud
  35 does ("1"/"0"), see the app config decision.
* **Feature**: view-only shares. A share's `attributes` are kept (layer
  schema step 34, `inplace.nc_share_attributes`, `share_attributes.rs`) and
  answered as given; `nc:share-attributes` shows them below the share.
  `permissions`/`download` false refuses `COPY` below the share, and `GET`
  when `shareapi_allow_view_without_download` is off; a reshare stays
  view-only and hides its download, a link of it keeps `hide_download`.
  Pinned in `test_view_only.py`, against the reference too.
* **Test**: the Behat harness' door (`inplace/tests/nc-behat/door.py`)
  forwards the testing app's `app/{app}/{key}` settings to the
  `provisioning_api` config endpoints, so Behat steps that set a sharing
  option reach the server.
