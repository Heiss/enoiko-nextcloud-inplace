---
type: Log Entry
title: Warnings about sign-ins from unusual networks, like Nextcloud's suspicious_login
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-23T00:40:00Z" }
---

* **Decision** (draft): [suspicious login](../decisions/nc-suspicious-login.md), a rule over sign-in history in place of Nextcloud's model; notification and mail as measured. Layer schema step 23 (`nc_login_queue`, `nc_login_addresses`, `nc_suspicious_logins`). `test_suspicious_login.py` passes on Enoiko; the suite now trusts `X-Forwarded-For` from localhost.
