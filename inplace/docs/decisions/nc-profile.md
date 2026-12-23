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
* **`cloud/users/{userid}`** answers the whole account to itself and to an
  administrator; upstream's answer for everyone else stays.

# Differences that stay

* **The page needs a sign-in.** Nextcloud shows what is `show` to visitors
  as well, so anyone who guesses a name gets a person's data. `show` and
  `show_users_only` are therefore the same here, but are kept apart for the
  day that changes.
* **A hidden address is hidden in the card too.** Nextcloud shows it there.
* **A profile is changed on Enoiko's pages** or by an administrator over the
  provisioning API. A person's own login password is not taken over Basic
  ([provisioning](nc-provisioning.md)).
* A fediverse name is checked for its form only. Nextcloud asks the other
  server, which would tell it who is here.
* Scopes are kept and shown but have no effect beyond `v2-private`: this
  server sends no address book to others.
* The email address is changed only through Enoiko's own confirmation.
