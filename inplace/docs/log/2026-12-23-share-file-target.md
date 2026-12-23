---
type: Log Entry
title: The sharer's share list names the recipient's place
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-23T19:40:00Z" }
---

* **Fix**: `file_target` of a user share in the sharer's list is where the
  recipient has the item ("name (2).txt" when they own that name), placed
  when first asked for as Nextcloud places a share when it is made
  (`share_mounts::target_of`). The answer to the creation keeps the
  sharer's name, as on the reference. Pinned in `test_share_visibility.py`.
  Found with Nextcloud's Behat sharing suite.
