---
type: Log Entry
title: Gap analysis compared, and what it still had open
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T11:26:00Z" }
---

* **Update**: every point of the first gap analysis is listed as done, open or left out on purpose ([gap analysis](../progress/gap-analysis.md)); the [roadmap](../progress/roadmap.md) says so too.
* **Creation**: the photo page has an archive, a choice of folders and this day in earlier years ([decision](../decisions/photo-library.md)).
* **Creation**: the apps show the text of a folder's `Readme.md` above its listing ([decision](../decisions/nc-rich-workspace.md)) and the files changed or commented on last ([decision](../decisions/nc-recommendations.md)).
* **Fix**: the OCS API answers in XML unless JSON is asked for, as scripts written for Nextcloud expect ([decision](../decisions/nc-ocs-xml.md)).
* **Fix**: `GET cloud/users/{userid}` answers 404 for an unknown account in version 2 and takes an administrator's password like the rest of the provisioning API ([decision](../decisions/nc-provisioning.md)).
* **Fix**: a server built without optimisation ran out of stack while a file was put into an album.
