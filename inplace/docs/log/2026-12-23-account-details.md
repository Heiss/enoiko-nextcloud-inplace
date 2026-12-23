---
type: Log Entry
title: The provisioning_api capability
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-23T04:40:00Z" }
---

* **Fix**: `provisioning_api` capability added (a completion of `cloud/users/{userid}` built here duplicated `one_user` from another thread and was dropped in the merge) ([provisioning](../decisions/nc-provisioning.md)). Pinned by `test_provisioning.py` on both targets.
