---
type: Decision
title: Password policy capability and calls, advertising only what Enoiko enforces
description: password_policy's generate and validate as measured, with Enoiko's minimum length as the only rule.
tags: [compatibility, security]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-22T19:30:00Z" }
---

# Context

The apps read the `password_policy` capability and call
`GET /ocs/v{1,2}.php/apps/password_policy/api/v1/generate` when a link is
protected with a password; the web share sheet checks a typed password
with `POST …/validate`. Upstream had neither, so "generate password"
failed.

Measured on the reference (35.0.4): any logged-in account may call both.
`generate` answers `{password}` of at least eight characters, at least
the minimum length, from Nextcloud's human-readable alphabet (no 0/O,
1/l/I). `validate` always answers 200 with `{passed: true}` or
`{passed: false, reason}`, the reason in Nextcloud's words ("Password
needs to be at least 10 characters long."). The capability carries the
two URLs, `policies.account` and the same flags at its top level.

# Decision

* `src/inplace/password_policy.rs` serves both calls (scopeless: they
  touch nothing of the account) and the capability block.
* The only rule is Enoiko's own minimum length
  (`OXICLOUD_AUTH_MIN_PASSWORD_LENGTH`), so `minLength` is that value and
  every other rule is advertised as off. Advertising a rule the server
  does not enforce would let an app accept a password the server takes
  anyway, or the reverse.
* Seam: the capabilities builder passes the base URL and the minimum
  length into `inplace::capabilities::extend`.

# Differences that stay

* Nextcloud's common-password list and the Have I Been Pwned check are
  not consulted (advertised `false`); the reference has both on.
* There is no separate `sharing` context; Nextcloud falls back to
  `account` when none is configured, as on the reference.
