---
type: Log Entry
title: Large accounts can be imported, again, and after a crash
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-22T21:15:00Z" }
---

* **Update**: `run.sh bulk` imports a generated account of any size, kills the importer on the way and measures time and memory. Findings fixed: a large account could not be imported a second time (statement timeout), and small files were slow. The import tells every 30 seconds how far it is ([decision](../decisions/importer-runs-per-account.md)).
