---
type: Decision
title: The share sheet's recipient search answers like Nextcloud's
description: sharees offers Nextcloud uids with display names, groups and typed addresses, as measured.
tags: [sharing, compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-22T16:40:00Z" }
---

# Context

Every app's share sheet calls
`GET /ocs/v2.php/apps/files_sharing/api/v1/sharees?search=…&itemType=…`
while a name is typed. Upstream's handler offered lowercase usernames as
label and `shareWith`, and nothing else.

Measured on the reference (35.0.4):

* users match on uid, display name and address; label is the display
  name, `shareWith` the uid, `shareWithDisplayNameUnique` the address;
  a whole-value match is under `exact.users`, the rest under `users`;
  the caller is never offered;
* groups match on name and come as `{label, value: {shareType 1,
  shareWith}}`, exact matches under `exact.groups`;
* a typed address comes under `exact.emails` as `shareType 4` (and as a
  federated `remotes` entry, which Enoiko has no counterpart for);
* `shareType[]` narrows; no `itemType` is 400 "Missing itemType";
* contacts from the caller's address books also appear under `emails`.

# Decision

* `src/inplace/sharees.rs` answers it, at a seam in the Nextcloud routes.
  Users come from the layer's uid and display-name tables over upstream's
  accounts, offering the same people upstream's share picker does:
  internal, active accounts. Groups come from upstream's group search.
* Addresses from the caller's own address books come under `emails`
  (`Name (address)`), exact when the whole address was typed.
* Not done: federated `remotes`; Enoiko has no federation.

# Consequences

Pinned by `test_sharees.py` and the group check in `test_share_mounts.py`
on both targets, and unit tests in `src/inplace/sharees.rs`.
