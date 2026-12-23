---
type: Decision
title: WebDAV SEARCH for the apps' media tab, search and favourites
description: basicsearch at /remote.php/dav/ in SQL over the caller's drive; each result rendered by a PROPFIND.
tags: [compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-22T23:45:00Z" }
---

# Context

The Android app fills its media tab, its search, "recently modified",
favourites and "open by file id" with WebDAV `SEARCH` (RFC 5323
basicsearch) sent to `/remote.php/dav/` (android-library
`NcSearchMethod`); the iOS app's media view does the same. Upstream
served `SEARCH` only below `files/<uid>/` and read the first literal of
any query as a file name, so the media tab stayed empty, and a date
from "recently modified" was searched for as a name.

Measured on the reference (35.0.4), scope `/files/<uid>[/<folder>]`:

* `like` is case-insensitive, `eq` exact; `gt`/`gte`/`lt`/`lte` on
  `getlastmodified` take Unix seconds or an ISO date; `and`, `or`,
  `not` and `is-collection` combine.
* Properties: `displayname`, `getcontenttype`, `getlastmodified`,
  `oc:size`/`getcontentlength`, `oc:fileid`, `oc:favorite`,
  `nc:upload_time`, `nc:creation_time`, `nc:last_activity`,
  `oc:owner-id`. Another property is a 400 ("requested search property
  is not a valid property for this scope").
* The scope folder is not a result. Folders are (size 0, no upload
  time). Order is `orderby` (names by byte value), then the file id;
  without `orderby`, the file id. `nresults` cuts; `firstresult` changes
  nothing.
* A scope that is not one of the caller's folders is a 500 with Sabre's
  "Search is only supported on directories".

# Decision

`src/inplace/dav/search.rs` serves `SEARCH` at the DAV root. The
`where` clause is compiled to SQL over the files and folders of the
caller's own drive below the scope folder (not trashed, not below a
trashed folder), with literals bound as parameters. Each result is then
rendered by a depth-0 `PROPFIND` of the selected properties through
`files::own_dav`, so properties and the read check are exactly a
PROPFIND's; a result the caller may not read drops out. The DAV root
gets the policy gate: `SEARCH` needs `files:ro`, the unauthenticated
probe (`OPTIONS`, `GET`, `HEAD`) stays public. A refused foreign scope
writes `nc_search.rejected`.

At most 1000 results are returned whatever `nresults` asks, and they
are rendered eight at a time. A query nested deeper than 64 elements is
malformed.

# Differences that stay

* Items in shares mounted into the caller's tree are not searched.
* The layer numbers files when a client first sees them, so ties and
  queries without an order use the creation time in place of the file
  id; the order is the same as long as ids were given in creation order.
* `nc:creation_time` compares as 0 (Enoiko keeps no client creation time
  for this), `nc:last_activity` as the later of modification and upload.
* Folder size compares as 0.
