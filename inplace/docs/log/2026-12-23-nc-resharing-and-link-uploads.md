---
type: Log Entry
title: Sharing on, and uploads through public links
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T05:20:00Z" }
---

* [Decision](../decisions/nc-resharing-and-link-uploads.md): recipients with the share permission pass files on as on Nextcloud, never with more than they have; what they passed on becomes the owner's, and their links end, with their own access.
* Public links take uploads: view, view and edit, or upload only, over `public.php/dav`, `public.php/webdav`, the page of the link and the share dialog. `files_sharing.resharing`, `public.upload` and `upload_files_drop` now say `true`.
* The importer still leaves links that take uploads out; `inplace::link_rights::write` and `inplace::reshare::allow` are there for it.
