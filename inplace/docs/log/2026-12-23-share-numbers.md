---
type: Log Entry
title: Shares - ids are numbers, as Nextcloud's clients parse them
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-23T14:20:00Z" }
---

* **Feature**: [share API](../decisions/nc-share-api.md): the OCS share API answers a share's `id` as a number (layer schema step 32, `inplace.nc_share_ids`) and takes the number or the UUID. Federated offers and reshare requests send that number as `providerId` / `senderId`. Found with Nextcloud's Behat sharing suite ("id is A_NUMBER"); pinned in `test_shares.py`.
* **Measured**: Nextcloud's Behat sharing suite against Enoiko went from 2 to 73 of 169 scenarios with this, the unknown-account fix and the OCS XML answers.
