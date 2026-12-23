---
type: Log Entry
title: Previews in Nextcloud's sizes
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T02:20:00Z" }
---

* **Decision** (draft): [previews](../decisions/nc-previews.md). Every address a client asks for a preview at answers in Nextcloud's sizes and types: by id and path, of versions, of the trash, of links, and of the picture inside OpenDocument and Krita files. No previewgenerator is needed. `test_previews.py` passes on both targets.
