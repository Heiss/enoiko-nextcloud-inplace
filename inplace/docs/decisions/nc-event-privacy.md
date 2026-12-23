---
type: Decision
title: Private events stay private in shared calendars
description: Recipients of a calendar and visitors of a published one never get private events, and readers see confidential ones as "Busy".
tags: [caldav, sharing, privacy, compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T15:10:00Z" }
sources:
  - id: privacy
    resource: ../../../src/inplace/event_privacy.rs
    title: What others see of an event
---

# Context

An event can carry `CLASS:PRIVATE` or `CLASS:CONFIDENTIAL`. People who marked
events so in Nextcloud, and shared the calendar, rely on what Nextcloud then
does with them.

# Measured on 35.0.4

| `CLASS` | recipient who may write | recipient who reads, visitor |
|---|---|---|
| none, `PUBLIC` | everything | everything, without alarms |
| `CONFIDENTIAL` | everything | when, how often, and "Busy" |
| `PRIVATE`, or one nobody knows | nothing | nothing |

* "Nothing" is 404 for the object, and it is missing from listings and
  reports. The class of a series' main entry counts for all of it.
* Of a confidential event remain `UID`, `CREATED`, `DTSTART`, `DTEND`,
  `DURATION`, `RRULE`, `RDATE`, `EXDATE`, `RECURRENCE-ID` and `CLASS`.
* Writing an event with the UID of a hidden one is refused with 409.

# Decision

The same, in the calendar services, so that it holds for every way to read a
calendar: DAV below both prefixes, REST, Enoiko's own pages, the dashboard and
published calendars. `src/inplace/event_privacy.rs` decides what a caller
sees; the owner sees everything.

The class is kept beside the event in `inplace.nc_event_class` (layer schema
step 216), filled by triggers from the stored text, because the columns
upstream filters by do not have it. A calendar without such rows costs one
small query.

# Consequences

* Ownership is what counts, not the role: somebody who may manage a calendar
  of another account does not see its private events either.
* An event that is made private disappears for the others at their next sync.
