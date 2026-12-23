---
type: Log Entry
title: Activity keeps flowing when a queued change's account is deleted
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-23T00:55:00Z" }
---

* Fix in the activity worker ([activity](../decisions/nc-activity.md)): a queued change whose actor was deleted before the worker ran failed the whole batch on `nc_activity_actor_fkey`, and every retry with it, so no account got activity any more. The actor is now shown as nobody, as `ON DELETE SET NULL` does for stored entries, and a drive whose owner is gone is skipped. Pinned in `test_activity.py`.
