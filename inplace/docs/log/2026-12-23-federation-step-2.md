---
type: Log Entry
title: Federated sharing, step 2 - receiving shares
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-23T07:25:00Z" }
---

* **Feature**: [federation](../decisions/nc-federation.md) step 2: shares from other servers are received with signature and origin checks and the reference's rate limit, shown as a notification with Accept and Decline, and answered through `remote_shares`, telling the sender (layer schema step 28). Mounting the accepted share is step 2b; until then incoming stays off outside the test suite.
