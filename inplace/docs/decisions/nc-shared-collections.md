---
type: Decision
title: Shared calendars and address books keep their Nextcloud address
description: Collections others share are listed as <uri>_shared_by_<owner> with the owner's name behind theirs; a recipient's own name, colour and removal live in a layer table.
tags: [caldav, carddav, sharing, compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-22T19:20:00Z" }
sources:
  - id: shared
    resource: ../../../src/inplace/dav/shared.rs
    title: Shared collections
---

# Context

The rehearsal of the move showed calendars shared with an account under their
UUID. Clients know them by Nextcloud's address: at the switch they would lose
the calendar they have and find another one.

# Measured on 35.0.4

* In the recipient's home: `<owner's uri>_shared_by_<owner's uid>`, named
  `Work (Alice Uppercase)`. `d:owner` is the owner's principal,
  `oc:owner-principal` says `principals/users/<uid>`, `oc:read-only` is `1`
  or empty.
* All rights but `write-acl` when writable. Otherwise a calendar can be read
  and its properties written; an address book can only be read.
* A recipient's `PROPPATCH` on a calendar, also a read-only one, changes name
  and colour for them alone.
* `DELETE` by the recipient takes a calendar out of their home; the others
  keep it. An address book shared with a group cannot be removed (403).

# Decision

The same, in `src/inplace/dav/shared.rs`. The address is computed from the
owner's URI and uid, so nothing has to be kept in step. The recipient's name,
colour and removal are rows of `inplace.nc_calendar_recipients` (layer schema
step 109). The importer fills them in the shares step, from `oc_properties`
and declined shares.

Removing hides the calendar and leaves the grant, as with
[shared folders](nc-share-mounts.md); shared with the person anew, it comes
back. Who may read or write is still decided by the services.

# Consequences

* Enoiko's own web pages show the owner's name and colour, and still list a
  calendar its recipient removed in a client.
* The recipient's order, visibility and the like are kept, too
  ([calendar settings](nc-calendar-settings.md)); other properties a client
  sets are acknowledged and not kept.
* A Depth-1 `PROPFIND` on one shared calendar is upstream's answer and names
  it as its owner does.
