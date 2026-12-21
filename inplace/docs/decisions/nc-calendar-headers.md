---
type: Decision
title: Calendar objects keep the VCALENDAR header their client sent
description: The layer stores the header lines of each calendar object and puts them back in place of upstream's fixed PRODID header on GET and REPORT.
tags: [caldav, compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-21T23:50:00Z" }
---

# Context

Nextcloud stores a calendar object as the client sent it, so a client
reads back its own `PRODID`, `CALSCALE` and `X-WR-*` lines. Upstream
Enoiko stores the components (`ical_data` per VEVENT/VTODO). On the way
out it wraps them in a fixed header,
`PRODID:-//Enoiko//NONSGML Calendar//EN`, so every object read back
carried Enoiko's header and the calendar-level lines were lost
(`caldav.event-roundtrip`).

# Decision

The Nextcloud DAV front (`src/inplace/dav/vcal_header.rs`) handles the
header lines between `BEGIN:VCALENDAR` and the first component:

* On a successful `PUT` it keeps those lines per object in
  `inplace.nc_calendar_object_headers` (layer schema step 6).
* On `GET` and in multistatus `calendar-data` it puts them back in place
  of upstream's header.
* A `DELETE` or `MOVE` drops the row, and so does deleting the calendar.

Components are upstream's and are not touched. If a header cannot be
stored or loaded, the answer falls back to upstream's header. That is the
behaviour before this decision, so no object is ever lost or refused
because of this.

Alternative considered: change upstream's storage to keep the whole body.
Rejected: that is a change to upstream's data model across REST, CalDAV and
the importer, and it could not be kept as a layer.

# Consequences

`caldav.event-roundtrip` matches, pinned by `test_calendar_header.py`. The
native `/caldav/` surface still answers with upstream's header. A `MOVE`
loses the header (the object keeps its components). No client is known to
move objects between calendars.
