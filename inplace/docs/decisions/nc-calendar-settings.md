---
type: Decision
title: Order, visibility, transparency and time zone of a calendar are kept
description: Properties clients set on calendars for themselves are stored per account in a layer table instead of being acknowledged and forgotten.
tags: [caldav, compatibility, importer]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T02:55:00Z" }
sources:
  - id: settings
    resource: ../../../src/inplace/dav/calendar_settings.rs
    title: Calendar settings
---

# Context

Upstream answers 200 to a `PROPPATCH` of any property and stores name,
description and colour only. A client that sorted or hid calendars found them
back in their old place, and the importer had nowhere to put what Nextcloud
knew.

# Measured on 35.0.4

* `a:calendar-order` is always answered, `0` unless set.
* `c:schedule-calendar-transp` is always answered, `opaque` unless set.
* `oc:calendar-enabled` is answered as `0` while the calendar is hidden and is
  404 otherwise, also after a client sets it to `1`.
* `c:calendar-timezone` is 404 until it is set.
* On a calendar shared with an account all four are the recipient's own. Until
  they set them, order and time zone are the owner's, it is shown, and it is
  `transparent`: other people's events do not make somebody busy.

# Decision

The same, in `inplace.nc_calendar_settings` (layer schema step 112), one row
per calendar and account. The dashboard leaves out hidden calendars, as
before. A subscription keeps its order where it was
([subscriptions](nc-calendar-subscriptions.md)).

The importer fills the table: from the calendar's row in Nextcloud for the
owner, from `oc_properties` for what is hidden and for shared calendars.

# Consequences

* Other properties are still acknowledged and not kept. Nextcloud keeps any.
* Enoiko's own calendar page does not know the settings.
* The generated birthday calendar always answers the defaults.
