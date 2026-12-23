---
type: Decision
title: Administrators can impersonate an account, like Nextcloud's impersonate app
description: An admin signs in as another account from the users table and back again; Nextcloud's refusals and messages kept.
tags: [compatibility, security]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-23T00:20:00Z" }
---

# Context

The instance being replaced runs Nextcloud's `impersonate` app (6.0.0 for
35.x): an administrator picks "Impersonate" on an account in the users
list, sees the instance as that account, and returns with "Logout" in the
user menu. Upstream Enoiko has no such switch, so the support workflow
("what does the user see?") was gone after the move.

Measured on the reference (`test_impersonate.py`, both targets):

* unknown account: 404 `{"message": "User not found"}`;
* oneself: 403 "Cannot impersonate yourself";
* an account that never signed in: 403 "Cannot impersonate the user
  because it was never logged in";
* a non-administrator: 403;
* otherwise 200 and the session acts as the account.

Nextcloud's switch is visible only to a browser: it renews the PHP
session id, and its own token check then signs a scripted client out on
the next request. The test therefore pins the switch and the way back on
Enoiko only.

# Decision

* `POST /api/admin/nextcloud/impersonate {user_id}` under the admin
  router (admin role and `admin:rw`, as every admin route). It checks
  Nextcloud's refusals in Nextcloud's order and with its messages, then
  mints an ordinary web session for the account, sets its cookies like a
  login, and records the session's token family with who started it
  (`inplace.nc_impersonations`, layer schema step 22).
* `GET /api/auth/nextcloud/impersonation` tells a session whether it is an
  impersonation and by whom; `POST …/impersonation/end` revokes the
  session (upstream's revoke, which also drops the cached session flags,
  so the token stops working at once, not at expiry) and mints the
  administrator a fresh session, if they are still an active
  administrator and the session they started from still lasts. Otherwise it is a 403 and the administrator signs in
  again.
* Upstream's ranks hold: an administrator impersonates users, only the
  server's owner impersonates administrators. Otherwise 403 "Insufficient
  permissions to impersonate user" (Nextcloud's administrators are equals).
* Every attempt, refusal, start and end is an audit line
  (`impersonation.requested`, `.denied` with reasons `user_not_found`,
  `self_impersonation`, `rank`, `never_logged_in`, `inactive`,
  `impersonator_not_admin`, `impersonator_signed_out`, `.started`, `.ended`), where Nextcloud logs
  a warning.
* Web client: an "Impersonate" entry in the admin users table (disabled
  with Nextcloud's reason for oneself and never-logged-in accounts) and a
  banner with "Back to <admin>" while impersonating. A banner rather than
  a user-menu entry, so the borrowed account is never forgotten.

Not carried over: Nextcloud's delegated and group administrators and its
"authorized groups" setting (default `admin`). Enoiko has no group
administrators, so the default, administrators only, is the whole rule.
The `impersonate.notifications` setting defaults to no notification on
Nextcloud and is not offered.

# Consequences

* An impersonation session is a normal session of the account: it shows
  in their session list and is revoked with their sessions.
* Deleting either account deletes the record (`ON DELETE CASCADE`).
