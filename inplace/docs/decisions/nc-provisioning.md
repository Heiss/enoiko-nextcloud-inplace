---
type: Decision
title: Provisioning API in the layer, with the login password for administrators
description: cloud/users and cloud/groups as measured, and the one door that takes an administrator's login password.
tags: [compatibility, security]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-22T18:10:00Z" }
---

# Context

Administrators script user management against Nextcloud's provisioning
API (`/ocs/v{1,2}.php/cloud/users…`, `cloud/groups…`), and Nextcloud's own
test suites create their accounts through it. Upstream answered only
`GET cloud/users/{userid}`; every other call was 404.

Measured on the reference (35.0.4):

* Only administrators (and sub-admins, which Enoiko does not have).
  Anyone else: 403 "Logged in account must be at least a sub admin"
  (v1: HTTP 200 with statuscode 403). An account reads its own groups;
  another account's groups are 998/404 to it.
* An administrator's **app password reads** (lists, details, groups) but
  every change answers 403 "Password confirmation is required".
  Scripts therefore send the administrator's **login password** over
  Basic auth. With a second factor enrolled, Nextcloud refuses that too.
* Statuscodes a script reads: create 101 (invalid login name, Nextcloud's
  character rule), 102 (exists), 104 (unknown group), 107 (password
  refused), 108 (no password and no address); edit 113 (unknown key),
  101 (invalid value); delete of an unknown account 998; membership 101
  (no group id), 102 (unknown group), 103 (unknown account), 105 (removing
  yourself from `admin`); group create 102 (exists), group delete 101
  (unknown), 102 (`admin`); enable/disable of an unknown account 101. v2
  answers 400 for these codes and 404 for 998.
* Lists are sorted case-insensitively; `search`, `limit`, `offset` apply.
* `admin` is a group whose members are the administrators.

# Decision

* `src/inplace/provisioning.rs` serves the calls over upstream's services
  (`admin_create_user`, `admin_reset_password`, `update_user_quota`,
  `set_user_active`, `delete_user_admin`, `change_user_role`, the subject
  group service), so their refusals (rank, self, owner) hold unchanged.
  Created accounts keep the uid as given in `inplace.nc_uids` and the
  display name in `inplace.nc_profiles`.
* **Declared, not checked in handlers:** reads need the admin role and
  `sharing:ro` (the roster area, like upstream's `cloud/users/{userid}`),
  so an administrator's app password reads as on Nextcloud. Changes need
  the admin role and `admin:rw`, which no app password carries; the
  gate's refusal is rewritten to Nextcloud's own 403 ("Password
  confirmation is required" for an administrator, the sub-admin message
  otherwise).
* **The login password, on these routes only** (`admin_password.rs`):
  Enoiko's Nextcloud door takes app passwords only. For the provisioning
  routes a Basic credential is first checked as the login password, with
  the guards of a sign-in: password sign-in allowed by policy, an active
  internal administrator with a password hash, not moved to OPAQUE, no
  TOTP enrolled, the sign-in lockout per account and address, and an
  `auth.login_rejected` audit line (`door = "nc_provisioning"`) for every
  refusal. The caller it yields carries `admin:rw` and `sharing:ro` only.
  Anything else goes on to the app-password door. Chosen as recommended
  on the card of 2026-12-22, under the standing rule that "like
  Nextcloud" is the answer.
* `admin` is the administrator role, as the importer reads it: listed
  among the groups, its members are the administrators, adding or
  removing changes the role.

# Differences that stay

* **E-mail address** (`key=email`) is refused with 101: Enoiko changes an
  address only through its own confirmation flow.
* **No password**: Nextcloud mails a link to set one; here 108 either way
  until that mail exists.
* **Default quota**: an account created without `quota` gets the role's
  default quota of the instance (Nextcloud: none unless configured).
* **A seeded group never goes empty**: upstream refuses removing the last
  member; Nextcloud allows an empty group.
* A non-administrator's login password is not taken here (401, not 403).
* Sub-admins, `subadmins` endpoints, `cloud/users/{userid}/subadmins` and
  the `additional_mail` keys are not served.

# Evidence

`inplace/tests/nc-compat/test_provisioning.py` passes on both targets;
`test_password_door_guards` pins the door's guards on Enoiko.

Update (2026-12-23): `GET cloud/users/{userid}` stays upstream's (it
decides who may see whom) but is completed like `cloud/user`: every account
field with its visibility scope, the Nextcloud uid and display name
(`src/inplace/ocs_user.rs`, seam in `interfaces/nextcloud/routes.rs`). The
capabilities carry `provisioning_api` as the reference does. Changing a
field over an app password is refused on both, so scopes are only shown.
