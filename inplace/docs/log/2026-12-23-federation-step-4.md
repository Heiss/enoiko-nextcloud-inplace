---
type: Log Entry
title: Federated sharing, step 4 - resharing and folder moves
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-23T11:00:00Z" }
---

* **Feature**: [federation](../decisions/nc-federation.md) step 4: a share received from another server can be shared on with an account on a third one, through its owner's server as on Nextcloud (`REQUEST_RESHARE`, `RESHARE_UNDO`, layer schema step 30), in both roles; folders move and copy across the edge of a mounted federated share.
* **Fix**: a share offer whose sender is on another server than its owner (a reshare) was refused; the reference takes it.
