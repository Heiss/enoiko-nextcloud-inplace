---
type: Log Entry
title: Federated sharing, step 2b - accepted shares are mounted
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-23T08:40:00Z" }
---

* **Feature**: [federation](../decisions/nc-federation.md) step 2b: an accepted remote share is a folder in the recipient's files, served from the sender's `/public.php/webdav` with the properties the reference gives a remote mount (`src/inplace/federation/mount.rs`, seam `handle_nc_webdav`). Reads, writes, moves inside, moving a file out or in, renaming and deleting the mount point work; incoming federation is now on by default (`ENOIKO_NEXTCLOUD_FEDERATION_INCOMING`). Not yet: moving a folder across the mount's edge, locks and PROPPATCH inside a mount.
