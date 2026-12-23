---
type: Log Entry
title: File links, reminders in the browser, dashboard layouts, rules for tags, deleting large accounts
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T00:35:00Z" }
---

* **Update**: Nextcloud's links to files (`/f/<id>`, `/apps/files/…`) open the file or folder in Enoiko ([decision](../decisions/nc-file-links.md)).
* **Update**: reminders can be set, changed and cleared in Enoiko's own web interface, with Nextcloud's presets ([decision](../decisions/nc-reminders-web.md)).
* **Update**: the importer brings the dashboard's widgets and statuses ([decision](../decisions/nc-dashboard.md)).
* **Update**: the importer brings the rules that tag files, those for everybody and each account's own ([decision](../decisions/nc-flow.md)). The importer suite uploads the same files to both servers and compares the tags.
* **Fix**: deleting a large account failed: the 30 seconds a statement may take ran out, or the browser or proxy hung up, and all of it was undone. It now has no time limit and goes on without the one who asked; `inplace/tests/nc-import/bulk.py` deletes its account that way.
