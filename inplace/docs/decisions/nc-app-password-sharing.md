---
type: Decision
title: App passwords may create shares and public links, as on Nextcloud
description: Nextcloud pairings carry sharing:rw; hand-made app passwords keep the sharing:ro default.
tags: [auth, sharing, compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-22T11:50:00Z" }
---

# Context

Upstream caps app passwords at `sharing:ro`, so a Nextcloud client's share
dialog, which creates user shares and public links over the OCS share API
with the app password it was paired with, got 403. On Nextcloud the same
request works. Peter chose "like Nextcloud" (2026-12-22).

# Decision

* The app password ceiling includes `sharing:rw`. `security` and `admin`
  stay out of reach, so an app password still cannot mint credentials or
  administer the instance.
* The default for an app password made by hand stays `sharing:ro`. A
  Nextcloud pairing (login flow v2) suggests `files:rw` plus `sharing:rw`
  for the desktop and mobile clients, and the user can narrow it on the
  grant page.
* Pairings minted before this change are widened once (layer schema step
  13), only rows with `origin = 'nextcloud'` that also carry `files:rw`:
  a token without file access must not share what it cannot read. A credential the user made
  by hand keeps exactly the scopes they chose.
* The importer takes `inplace::shares::nextcloud_app_password_scopes()`
  (the default plus `sharing:rw`) for migrated tokens with file access.
  Upstream's default stays as it is, so its pins hold.

# Consequences

`sharing.public-link` leaves `known_gaps.toml`, and the two share tests in
`test_shares.py` run on Enoiko instead of skipping. Pinned in
`src/inplace/shares.rs` (`nextcloud_pairings_may_create_shares`).
