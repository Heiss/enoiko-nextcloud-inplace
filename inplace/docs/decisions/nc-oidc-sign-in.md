---
type: Decision
title: Single sign-on finds the account Nextcloud gave the person
description: The uid is computed from the token as user_oidc does it, the provider's settings and callback address come over, and who has not moved yet gets no empty account.
tags: [importer, oidc, authentication, compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-22T22:25:00Z" }
sources:
  - id: sso
    resource: ../../../src/inplace/sso.rs
    title: The rule and the routes
  - id: import
    resource: ../../../src/inplace/import/sso.rs
    title: What the importer brings
---

# Context

The importer linked an account to its identity when Nextcloud still had a
session row for it. Those rows go away. All others were left to Enoiko's match
by e-mail address, which needs the provider to vouch for the address, leaves
administrators out, and fails when the address differs. Then the person got a
new, empty account. A person who had not moved yet got one too, and it stood
in the way of their import.

# Measured on 35.0.4 with user_oidc 8.11.0

Real sign-ins with a test provider:

* The account is the uid, and the uid is one claim of the ID token: `sub`, or
  what `--mapping-uid` names. Subject and e-mail address do not matter: the
  same name with another subject opens the same account, the same subject with
  another name a different one.
* With `--unique-uid=1`, the default, the uid is the hex SHA-256 of
  `<provider id>_0_<claim>`.
* Local accounts open too, without regard to case. With `soft_auto_provision`
  off they are refused, except when `auto_provision` is off as well.
* No second factor is asked for, also of an account that has TOTP.
* The callback is `/apps/user_oidc/code`.

# Decision

* **First sign-in: Nextcloud's rule.** The importer brings each provider's
  rule (`inplace.nc_oidc_providers`, layer schema step 110). An identity no
  account is linked to is given the account of its uid, and linked.
* **After that: issuer and subject**, as for every Enoiko account. This is
  stricter than Nextcloud: a name that passes to somebody else opens nothing.
* **The rule holds for its own issuer.** At any other provider people could
  call themselves what they like. One exception: an account already linked may
  move to another issuer on the same host when subject and uid both agree,
  because some providers have one issuer per application.
* **Who is still in Nextcloud is turned away** with a message that says so
  (`inplace.nc_accounts`, refreshed by every run of the importer).
* **The provider's settings come over** if Enoiko has none: address, client,
  secret, scopes, and whether strangers get an account. Enoiko answers under
  Nextcloud's callback, login and back-channel logout addresses, so nothing
  changes at the provider.

# Consequences

* Enoiko has one provider. Of several, the one with the most accounts comes
  over and the importer names the others; their people need the link made by
  hand or by verified e-mail address.
* Without pretty URLs Nextcloud's callback is `/index.php/apps/user_oidc/code`.
  The importer cannot see that; `OXICLOUD_OIDC_REDIRECT_URI` sets it. Enoiko
  answers under both.
* An account that is deliberately not moved keeps its person out until the
  person gets a new account by hand.
