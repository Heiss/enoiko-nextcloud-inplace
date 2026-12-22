---
type: Decision
title: Nextcloud app passwords keep working
description: Imported app passwords are ordinary Enoiko app-password rows holding Nextcloud's own token digest, checked with Nextcloud's secret.
tags: [importer, authentication, security]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-22T00:20:00Z" }
---

# Context

Every phone and desktop client signs in with an app password it stored
years ago. Nextcloud keeps only `sha512(token + secret)` of it
(`oc_authtoken.token`), where `secret` is from `config.php`. Without these
rows every device would have to be signed in again.

# Decision

The importer writes each valid app password as an ordinary row in
`auth.app_passwords`, with the digest in place of the Argon2 hash
(`$nc-sha512$<hex>`) and a lookup prefix made from the digest. Nextcloud's
`secret` is stored in `inplace.nc_instance`. `src/inplace/nc_tokens.rs`
derives the digest from what the client sends; two small seams in
`app_password_service.rs` call it.

* Listing, revoking, scopes, rate limiting and audit are upstream's and
  apply unchanged.
* A token restricted to "no file access" loses the files and the sharing
  scope. Measured on the reference with such a token: creating a share
  answers `404`, and the list of shares is empty. A public link would be a
  way around the restriction.
* Browser sessions, expired tokens, tokens marked for remote wipe and tokens
  whose password became invalid are not taken over.
* A client that signs in with a login name other than the uid (an email
  address) is resolved through `inplace.nc_login_names`, and only when no
  account has that name itself.

# Consequences

* The digest is a fast hash. That is safe for these tokens only because
  Nextcloud generates them (72 random characters); a password chosen by a
  person is never stored this way.
* `inplace.nc_instance.secret` is as sensitive as the rest of the `auth`
  schema and belongs in the same backups.

# Rejected alternatives

* **Rehash to Argon2 at first use** — needs a second code path that writes
  during sign-in and gains nothing for random 72-character tokens.
* **New app passwords for everyone** — every device would need attention.
