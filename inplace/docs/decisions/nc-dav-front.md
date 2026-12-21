---
type: Decision
title: Nextcloud's DAV tree is a front over upstream's CalDAV/CardDAV
description: /remote.php/dav/ discovery, principals and the calendar/address-book homes are rendered by the layer; object-level requests are forwarded to upstream's handlers with hrefs mapped.
tags: [caldav, carddav, compatibility, roadmap-2]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-21T02:00:00Z" }
sources:
  - id: code
    resource: ../../../src/inplace/dav/mod.rs
    title: The DAV front
  - id: golden
    resource: ../../tests/nc-compat/golden/
    title: Recorded Nextcloud 35.0.4 answers
---

# Context

DAVx5, iOS/macOS accounts and the desktop client discover calendars and
contacts from `/remote.php/dav/`: `current-user-principal`, then the
principal's home sets, then a Depth-1 PROPFIND on
`/remote.php/dav/calendars/<uid>/` and `/remote.php/dav/addressbooks/users/<uid>/`.
They cache every href they find. Upstream Enoiko serves CalDAV under
`/caldav/<calendar-uuid>/` and CardDAV under `/carddav/<book-uuid>/`, and
its `.well-known` redirects pointed there.

# Decision

* **Discovery and collections are rendered by the layer** (`src/inplace/dav/`):
  `/remote.php/dav/`, `principals/users/<uid>/`, both homes and each
  collection's Depth-0 PROPFIND, with Nextcloud's prop set, privilege sets
  and collection names[^golden].
* **Everything below a real collection is forwarded** to upstream's CalDAV /
  CardDAV router under its own path (`/caldav/<uuid>/<rest>`), and the
  collection prefix in an XML answer is mapped back to the Nextcloud href.
  PUT preconditions, calendar-query, multiget, sync-collection and PROPPATCH
  therefore have one implementation, upstream's. A collection UUID cannot
  occur elsewhere in a document, so the mapping is an exact substring swap.
* **Collection URIs** (`personal`, `contacts`, or what a client chose) live in
  `inplace.nc_calendars` / `inplace.nc_address_books` (layer migrator step 2,
  `src/inplace/schema.rs`); the importer writes them. A collection without a row is served under its UUID, so calendars
  made in Enoiko's UI appear too.
* **Fresh accounts:** upstream provisions one calendar and one address book
  per account. If none of an account's collections has a URI yet, the oldest
  one becomes `personal` / `contacts`, and the calendar gets Nextcloud's
  default colour if it has none — what a fresh Nextcloud account shows. One is
  created if the account owns none.
* **Collections Enoiko does not have** — `inbox`, `outbox`, the calendar
  `trashbin`, `contact_birthdays`, and the generated address books
  `…contactsinteraction--recent` and `…--system` — are listed as empty,
  read-only collections. A client's cached listing stays the same at
  cut-over; nothing can be written into them.
* `.well-known/caldav` and `.well-known/carddav` redirect to `/remote.php/dav/`
  (two seams), as Nextcloud does. Upstream's `/caldav/` and `/carddav/`
  surfaces are unchanged.
* The policy gate runs on these routes: calendars and address books are the
  `calendar` / `contacts` areas (`DAV_AREAS`, one seam); discovery is
  scopeless, like OCS `cloud/user`.

# Rejected

* **Rewrite upstream's whole answers.** Its collection PROPFINDs carry a
  different prop set, and synthetic collections cannot be spliced in reliably.
* **Re-implement the object level.** Would fork iCalendar/vCard handling and
  its authorization from upstream's.

# Open (tracked in known_gaps.toml / roadmap)

* `calendar-data` comes back with Enoiko's PRODID: upstream stores the
  components, not the VCALENDAR wrapper.
* MKCALENDAR / extended MKCOL on a new URI is not implemented yet (404).
* A Depth-1 PROPFIND on a single collection is forwarded, so its collection
  entry has upstream's prop set.
* Other accounts' principals answer 404; shared collections appear under
  their UUID rather than Nextcloud's `<uri>_shared_by_<owner>`.
* Display names (principal `displayname`) are the uid until item 5.
