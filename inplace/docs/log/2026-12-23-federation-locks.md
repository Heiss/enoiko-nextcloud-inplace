---
type: Log Entry
title: Federated sharing - locks and properties inside a mounted share
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-23T13:00:00Z" }
---

* **Feature**: [federation](../decisions/nc-federation.md): LOCK, UNLOCK and PROPPATCH work inside a mounted federated share as between two Nextclouds (measured): locks and favorites stay on this server (layer schema step 31), other properties go to the sender. `/public.php/webdav` takes a PROPPATCH of `lastmodified`.
* **Measured**: the resharer's half of resharing between two real Nextcloud servers over https; it matches what step 4 built.
