---
type: Log Entry
title: App config - administrator settings kept, share expiry follows them
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-23T14:40:00Z" }
---

* **Feature**: [app config](../decisions/nc-app-config.md): Nextcloud's administrator settings are kept by their app ids and keys (layer schema step 33) and changed through `provisioning_api`'s config endpoints, as measured on the reference. New user, group and link shares get Nextcloud's default and enforced expiry from them. Pinned by `test_app_config.py` and `test_share_expiry.py`.
