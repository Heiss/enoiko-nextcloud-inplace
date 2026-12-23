---
type: Decision
title: File properties the clients ask for are answered as Nextcloud does
description: supportedlock, reminder-due-date, share-attributes, is-federated, oc:tags and MS-Author-Via.
tags: [compatibility, clients, webdav]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-23T04:45:00Z" }
---

# Context

The desktop, Android and iOS apps PROPFIND a fixed property list. The
reference answers each of the following with 200; upstream left them out,
which a client reads as "absent":

* `d:supportedlock`: exclusive and shared write locks, on files and
  folders; `d:lockdiscovery` is still absent here, an empty one would claim
  no lock while a WebDAV lock is held.
* `nc:reminder-due-date`: the caller's file reminder (`files_reminders`),
  in the same form as the OCS API, else empty.
* `nc:share-attributes` `[]`, `nc:is-federated` empty, `oc:tags` empty,
  folders also `nc:rich-workspace-file` empty.
* OPTIONS sends `MS-Author-Via: DAV`, which Windows' WebDAV client and
  Office read before writing.

Upstream answers its whole property set whatever the request names
(`webdav_handler.rs`, on purpose). Nextcloud answers only what is named,
with a 404 propstat for the rest; clients ignore extra properties, so that
stays as it is.

# Decision

* The short constants go with the other extras in `src/inplace/props.rs`,
  true for every node here: shares carry no attributes, there is no
  federation, the old per-user tags are not kept.
* `d:supportedlock` (long) and `nc:reminder-due-date` (a query) are added
  only when asked for, like `nc:system-tags` (`dav/tag_props.rs`).
* `MS-Author-Via` rides the existing OPTIONS seam (`inplace::files`).
* Pinned by `test_asked_props.py` on both targets.
