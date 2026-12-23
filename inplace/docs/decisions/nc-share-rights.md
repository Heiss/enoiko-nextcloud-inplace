---
type: Decision
title: A share allows what its bits say
description: A share with a person or group made through the Nextcloud API keeps Nextcloud's permission bits beside upstream's role, and the authorization engine goes by them.
tags: [sharing, authorization, webdav]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T14:30:00Z" }
---

# Context

Upstream gives a role, Nextcloud five bits: read 1, change 2, add 4,
delete 8, share on 16. The layer translated the bits to the nearest role
([nc-share-api](nc-share-api.md)). Nextcloud's own suites showed what that
costs: a folder shared with all rights, the usual case in a family or team,
could not be tidied by its recipients. They got 403 where Nextcloud deletes,
although `oc:permissions` told the clients they could. In the other
direction, "change, but add nothing" let the recipient add, and somebody
without the right to delete could still move files out of the owner's folder.

# Decision

* The bits are kept with the grant (`inplace.nc_grant_rights`). The role stays
  what Enoiko's pages show and what everything reads that knows no bits.
* **The engine decides by the bits**, in the two queries that look for a grant
  on a file or on the folders above it. This is the one place behind every
  door: WebDAV, the REST API and the web pages. A grant without bits is its
  role, so upstream's own shares mean what they meant. Bits of several shares
  add up, as on Nextcloud.
* The right to delete is for what is in the shared folder. The folder itself
  is its owner's: deleting it through WebDAV takes it out of the recipient's
  tree, and by its id it is refused.
* Whoever may not delete may not move things to another folder either.
* Nobody passes on more bits than they hold, by a share or by a link.
* Another role chosen in Enoiko's pages drops the bits.
* The importer brings the bits of every share along.

What a recipient deletes goes to the owner's trash bin. On Nextcloud the
recipient gets a copy in their own as well; here only the owner can restore it.

# Consequences

Pinned by `test_share_rights.py`, whose table is measured on the reference.
Not like Nextcloud: moving a file into a folder that only takes additions
under a new name is refused, because it is moved first and renamed there.
