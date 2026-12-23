---
type: Decision
title: An account's profile, with who sees each part of it
description: Profile fields with Nextcloud's scopes and visibility, the profile page, and the card at a name.
tags: [compatibility, profile, privacy]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T02:20:00Z" }
---

# Context

Nextcloud's `profile` app gives each account a page (`/u/<uid>`) with what
the person says about themselves, and clients show a card at a name
(`hovercard/v1`). Both were 404 here, and `cloud/user` answered every field
empty. Measured on the reference (35.0.4), pinned by
`inplace/tests/nc-compat/test_profile.py`:

* A field has a **scope** (how far it may travel: private, local, federated,
  published) and a **visibility** on the page (`show`, `show_users_only`,
  `hide`). Address, email and phone start as `show_users_only`, the rest as
  `show`. Hidden means hidden from oneself too; private only from others.
  Any other word for the visibility is accepted and hides.
* A profile that is switched off answers 400, an unknown account 404. The
  card still shows the time and the address.
* **The page is open to visitors.** They see what is `show` and not private,
  for an account that is in use and has a page. Whoever has no page looks the
  same as a name nobody has. The OCS calls are 401 to visitors.
* `profile.enabled=false` in Nextcloud's configuration ends all pages at once
  (OCS 400, no "View profile" on the card), `profile_enabled_by_default=0`
  gives new accounts none until they choose one.
* Values are checked: a phone number with its country, `http(s)` for a
  website, a time zone that exists, 2048 letters at most.
* Every change needs the login password: over an app password it is a 403
  "Password confirmation is required".
* An administrator reads and changes the fields of others but neither reads
  nor changes their scopes.

# Decision

* **`inplace.nc_profile_fields`** (layer schema step 206) has a row for each
  field that is not as Nextcloud starts it, under Nextcloud's names. Display
  name, address and picture stay where they are; only their scope and
  visibility are kept here. `profile::replace` stores a whole profile for the
  importer, with the same checks.
* **`src/inplace/profile/`** serves the OCS calls and, for Enoiko's own
  pages, `/api/profile`. The fields are edited in a card on the profile page,
  and `/u/<uid>` is a page of the web client.
* **Who may look at an account is upstream's rule** (`get_user_profile`). Who
  it hides an account from gets the 404 of an account that does not exist.
* **Visitors get the page from `/api/public-profile/<uid>`**, with the fields
  that are `show`. Its one 404 does not tell a missing account from one
  without a page, and asking for name after name is limited per address (60 a
  minute, `OXICLOUD_RATE_LIMIT_USER_PROFILE_*`). The page is `noindex`, as
  every page of the web client.
* **Two switches of the operator**, both on as on Nextcloud:
  `ENOIKO_NEXTCLOUD_PROFILES=false` ends all pages,
  `ENOIKO_NEXTCLOUD_PROFILES_BY_DEFAULT=false` leaves the choice to each
  account.
* **`cloud/users/{userid}`** answers the whole account to itself and to an
  administrator; upstream's answer for everyone else stays.

# Differences that stay

* Where `OXICLOUD_EXPOSE_SYSTEM_USERS` is off, accounts are hidden from each
  other, and then from visitors too: there are no public pages.
* The default for accounts counts for every account that has not chosen, not
  only for new ones.
* **A hidden address is hidden in the card too.** Nextcloud shows it there.
* **A profile is changed on Enoiko's pages** or by an administrator over the
  provisioning API. A person's own login password is not taken over Basic
  ([provisioning](nc-provisioning.md)).
* A fediverse name is checked for its form only. Nextcloud asks the other
  server, which would tell it who is here.
* Scopes are kept and shown but have no effect beyond `v2-private`: this
  server sends no address book to others.
* The email address is changed only through Enoiko's own confirmation.
