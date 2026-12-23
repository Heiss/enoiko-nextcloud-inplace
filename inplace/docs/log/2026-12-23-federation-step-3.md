---
type: Log Entry
title: Federated sharing, step 3 - sharing with other servers
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-23T09:30:00Z" }
---

* **Feature**: [federation](../decisions/nc-federation.md) step 3: `shareType=6` shares a file or folder with an account on another server, offered there with a signed request carrying the share's token (layer schema step 29); unsharing, the other server's accept and decline, the sharee search's `remotes` and `shareinfo` work as on the reference. Both directions of federation are now on by default.
