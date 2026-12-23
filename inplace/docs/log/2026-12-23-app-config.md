---
type: Log Entry
title: App config - administrator settings kept, share expiry follows them
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-23T14:40:00Z" }
---

* **Feature**: [app config](../decisions/nc-app-config.md): Nextcloud's administrator settings are kept by their app ids and keys (layer schema step 33) and changed through `provisioning_api`'s config endpoints, as measured on the reference. New user, group and link shares get Nextcloud's default and enforced expiry from them. Pinned by `test_app_config.py` and `test_share_expiry.py`.
* **Feature**: the share sheet and new shares follow Nextcloud's sharing settings: excluded groups, user enumeration (off, restricted to groups, full matches), sharing only with group members, group sharing off. Pinned by `test_sharee_rules.py`.
* **Fix**: the sharee search answers on OCS v1 too (it answered 998); Nextcloud's Behat sharees suite went from 5 to 16 of 85 with that alone. Pinned in `test_sharees.py`.
* **Feature**: enforced link passwords (`shareapi_enforce_links_password`) for links and shares by mail, and the sharing capabilities (password, expiry, group sharing) follow the settings, so clients ask for what the server enforces. Pinned in `test_share_expiry.py`.
