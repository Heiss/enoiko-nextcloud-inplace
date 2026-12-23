---
type: Log Entry
title: Complete account details and the provisioning_api capability
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-23T04:40:00Z" }
---

* **Fix**: `cloud/users/{userid}` answers every field Nextcloud does, with scopes, as the Android app's account screen reads it; `provisioning_api` capability added ([provisioning](../decisions/nc-provisioning.md)). Pinned by `test_provisioning.py` on both targets.
