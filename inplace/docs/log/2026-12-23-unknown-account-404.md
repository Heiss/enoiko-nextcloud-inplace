---
type: Log Entry
title: Provisioning - an unknown account is 404 "User does not exist"
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-23T13:20:00Z" }
---

* **Fix**: `GET cloud/users/{userid}` for an account that does not exist answers 404 "User does not exist" to every caller, HTTP 404 on v2, as Nextcloud does. It answered HTTP 200 with "User not found", so Nextcloud's integration suites, which create an account only when this lookup fails, never created theirs and nearly every Behat sharing scenario failed on sign-in. Pinned by `test_provisioning.py::test_unknown_account_does_not_exist`.
