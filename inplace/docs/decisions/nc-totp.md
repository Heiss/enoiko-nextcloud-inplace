---
type: Decision
title: Accounts that had TOTP in Nextcloud keep a second factor
description: Native TOTP for password accounts in the fork - login second step, enrolment, backup codes, importer keeps secrets; app passwords and OIDC unaffected.
tags: [auth, security, compatibility, importer]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-22T07:40:00Z" }
---

# Context

Nextcloud ships `twofactor_totp` and `twofactor_backupcodes`, and the
reference has both enabled. An account that enrolled TOTP has to give a
code at every browser login, including the login flow that pairs a
desktop or mobile client.

Upstream Enoiko has no second factor of its own. Its plans leave native
TOTP and WebAuthn out of scope, and MFA is delegated to the OIDC identity
provider (`docs/plan/auth-simplification.md`). The importer counts TOTP
registrations and drops them (`src/inplace/import/account.rs`). An account
moved over therefore loses its second factor without notice. The
Security axis in `VISION.md` is absolute, so that is a downgrade we may
not make silently.

# Measured on the reference (35.0.4, user with TOTP enabled)

| request | answer |
|---|---|
| WebDAV `PROPFIND` with the login password (Basic) | `401`, `PasswordLoginForbidden` ("password login forbidden") |
| OCS with the login password | `401`, OCS status 997 |
| `GET /ocs/v2.php/core/getapppassword` with the login password | `401` |
| browser `POST /login` with the right password | `303` to `/login/challenge/totp` |
| any page before the code is given | `303` to `/login/selectchallenge` |
| app password (Basic) | works; app passwords are never asked for a code |

Enoiko already accepts only app passwords on the Nextcloud surface's
Basic auth, for every account. The first three rows therefore hold already,
and more strictly. What is missing is the browser login.

# Decision (proposed)

The fork gets native TOTP for **password accounts**, in the layer:

* **Store.** `inplace.nc_totp` (user, secret encrypted at rest, state,
  last used time step, so a code works once) and
  `inplace.nc_totp_backup_codes` (hashed, single use). The layer creates
  them in a new schema step. The importer fills them from
  `oc_twofactor_totp_secrets` and `oc_twofactor_backupcodes`. It can
  decrypt the secrets with the Nextcloud instance secret it already keeps.
* **Login.** `POST /api/auth/login` answers an enrolled account with a
  short-lived challenge instead of tokens. A second call with the challenge
  and a TOTP or backup code issues the tokens. The code is checked in the
  service layer and gets the same lockout and audit lines as a password
  (`auth.login_rejected`, `reason = "bad_totp"`).
* **Other doors.** A magic link is refused for an enrolled account, which
  is the third branch upstream's plan foresees. OIDC accounts are
  unaffected, because their MFA belongs to the IdP. App passwords bypass
  the second factor, as in Nextcloud. Creating a new app password through
  the login flow goes through the browser login, so it is covered there.
* **UI.** The SPA's login page asks for the code when the challenge
  comes back. The account page enrols (QR code, confirmation code) and
  disables TOTP, and shows the backup codes once. These are seams in
  upstream's frontend, registered like the server seams.

# Alternatives

* **Delegate to the IdP (upstream's stance).** Imported TOTP users would
  have to be moved to OIDC accounts first. That conflicts with the
  drop-in goal and needs an IdP that this deployment may not have.
* **Import without enforcing.** Keep the secrets but do not ask for them.
  This is the same silent downgrade with extra data.

# Settled while building it

* **Key for encryption at rest.** Derived from `ENOIKO_TOTP_KEY` when set,
  otherwise from the JWT secret, as upstream already derives the WOPI
  secret. Each row stores the key's fingerprint, so a changed key is
  logged as `totp.key_mismatch` rather than reported as a wrong code.
  Rotating the JWT secret without setting `ENOIKO_TOTP_KEY` to the old one
  therefore turns off every enrolled account's codes, though not their
  backup codes. The import playbook says so.
* **The code travels in the login body** (`LoginDto.totp_code`, OPAQUE
  `totpCode`). A correct password without it answers `401 TotpRequired`
  and does not count for the lockout. A wrong code answers `401
  TotpInvalid` and does count.
* **Enrolment API** `/api/auth/totp` (status, setup, confirm, disable,
  backup-codes), scope `security` like app passwords, so an app password
  cannot switch TOTP off. Changes to an enabled setup take a current code,
  with as many wrong ones as at the sign-in, then `429 TotpLocked`.

# Order of work

1. Server: tables, login doors, enrolment API (pinned by
   `inplace/tests/nc-compat/test_totp.py`).
2. SPA: code field on the login page, enrolment on the account page
   (`frontend/src/lib/inplace/`, pinned by `totpLogin.test.ts`).
3. Importer: secrets and backup codes from Nextcloud
   (`src/inplace/import/two_factor.rs`, pinned by `inplace/tests/nc-import`).
   Done.

# What the importer takes over

* Only a secret that a code has confirmed. An enrolment begun and never
  finished protects nothing in Nextcloud either.
* Backup codes with Nextcloud's own Argon2 hash; one used there stays used.
  Older bcrypt hashes are not taken over, and the report says so.
* A secret that cannot be read, or that uses another algorithm than SHA-1, is
  a *problem*: the account stays switched off rather than losing its second
  factor.
* Other second factors (security keys, codes by e-mail) do not exist in
  Enoiko. The report names them for each account that uses one.

# Open points

* The SPA's new strings carry English fallbacks only; the 16 locale files
  are upstream's and get the keys with the next locale pass.
* No QR code yet: the account page shows the key and an `otpauth:` link.
  A QR renderer would be a vendored, lazily loaded script.
* Whether an admin may force TOTP for all accounts (Nextcloud's
  "enforce two-factor"). Not needed for the move, so later.
