---
type: Decision
title: Calendar programs find people and groups by name
description: principal-property-search over DAV, with the same people the share sheet finds.
tags: [caldav, compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T15:10:00Z" }
sources:
  - id: search
    resource: ../../../src/inplace/dav/principal_search.rs
    title: The search
---

# Context

Calendar programs offer names while an attendee is typed. They ask with
`DAV:principal-property-search` (RFC 3744).

# Measured on 35.0.4

* People are found by a part of their displayed name, in any case, or by
  their whole address; groups by a part of their name. Any other property
  finds nobody.
* Asked at `/remote.php/dav/`, only a search with
  `apply-to-principal-collection-set` finds somebody; at `principals/users/`
  and `principals/groups/` the ones there.
* `Depth` other than 0 and an empty search text are refused with 400.
* `principal-search-property-set` names the two properties.

# Decision

The same, over the search the [share sheet](nc-sharees.md) uses, so that
nobody is found here whom sharing would not show. At most 100 are answered.
An app password needs the calendar scope.
