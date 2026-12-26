---
type: Log Entry
title: 2026-12-23, file requests, tags for groups and searching calendars
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T16:40:00Z" }
---

* **Creation**: file requests, links for uploads that ask everybody for a name
  and give each a folder
  ([decision](../decisions/nc-resharing-and-link-uploads.md)); also in
  Enoiko's own share dialog and page.
* **Creation**: tags that only the members of some groups may assign
  ([decision](../decisions/nc-system-tags.md)); the importer brings the groups.
* **Fix**: `calendar-query` heeds the filters by property, parameter and
  contained component. A program that looked for one event by its UID was
  answered with the whole calendar.
* **Fix**: the date a client sets on a folder is not overwritten by uploads that
  came before it.
