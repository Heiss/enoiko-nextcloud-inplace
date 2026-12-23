---
type: Log Entry
title: Limits and checks reviewed in the layer
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T08:00:00Z" }
---

* **Update**: request bodies, stored files read whole, nested search queries, calendar feeds and the expansion of recurring events each have a limit of their own (`src/inplace/limits.rs` and the modules concerned).
* **Update**: impersonation keeps upstream's ranks ([decision](../decisions/nc-impersonate.md)), a user lock takes the right to write ([decision](../decisions/nc-files-lock.md)), changes of TOTP count wrong codes ([decision](../decisions/nc-totp.md)), and an editing session ends with the account.
* **Update**: commands started by a rule get the values as variables ([decision](../decisions/nc-flow-scripts.md)).
