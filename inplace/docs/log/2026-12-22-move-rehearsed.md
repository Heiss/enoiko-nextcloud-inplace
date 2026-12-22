---
type: Log Entry
title: The whole move from Nextcloud is rehearsed
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-22T20:15:00Z" }
---

* **Update**: the whole move is rehearsed (`inplace/tests/nc-import/rehearse.py`, in CI): Nextcloud in use, a desktop client, the switch, shares. Findings fixed: `import --all --replace` brings every account up to date; what others hold of an account survives its second import (schema step 109). The [playbook](../playbooks/import-from-nextcloud.md) has the order.
