---
type: Decision
title: The server tells the other people of an event
description: Invitations, answers and cancellations go into the calendars of the accounts concerned and out by mail; free and busy times are answered over the outbox.
tags: [caldav, mail, compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T16:10:00Z" }
sources:
  - id: scheduling
    resource: ../../../src/inplace/scheduling/mod.rs
    title: Scheduling
  - id: links
    resource: ../../../src/inplace/scheduling/links.rs
    title: Answers by link
  - id: outbox
    resource: ../../../src/inplace/scheduling/freebusy.rs
    title: Free and busy times
---

# Context

A calendar program leaves invitations to a server that announces
`calendar-auto-schedule`. Enoiko announced it and told nobody: whoever
invited somebody after the move would have waited for an answer in vain.

# Measured on 35.0.4

* When the organizer stores an event, everybody on its list who has an
  account finds it in the calendar `personal`, without the organizer's alarm,
  and everybody gets a mail. The stored event says how each was reached
  (`SCHEDULE-STATUS`), so the answer to the `PUT` has no `ETag`.
* An answer (`PARTSTAT`) goes into the organizer's copy and out as a mail. One
  date of a series that is declined becomes an exception there.
* Who deletes an invitation declines it, unless the request says
  `Schedule-Reply: F`.
* Somebody taken off the list, and everybody when the event is deleted, keeps
  it as cancelled (`STATUS:CANCELLED`).
* Nobody is told with `SCHEDULE-AGENT=CLIENT`, or when the event has another
  organizer. There are no mails about events that are over, or when nothing
  a person would notice has changed.
* The mail has links to accept, to decline and for more
  (`/apps/dav/invitation/<what>/<token>`). They answer 200, with the outcome
  as text.
* A `VFREEBUSY` posted to the outbox answers when others are busy, not with
  what.

# Decision

As measured, for changes over `/remote.php/dav/calendars/`. The object is
stored first; what others are told follows from the difference between the
version before and the new one. One event is handled by one request at a time,
so two answers at once do not undo each other.

Whoever may write in somebody's shared calendar invites and answers in the name
of its owner, as on Nextcloud.

The tokens of the links live in `inplace.nc_invitations` (layer schema step
217) and end with the event; `links::store` takes one over, for the importer.

# Different on purpose

* A recipient's own alarms stay when the organizer changes the event.
* An event of the same UID by another organizer is not replaced, so nobody can
  overwrite an entry by inviting to it.
* Mails are plain text with the event attached, their dates written as
  `2027-01-10 10:00`. People without an account are written to in the
  language of the sender.
* One change writes to 250 people at most.

# Not supported

* Events changed over upstream's `/caldav/` tell nobody. Enoiko's own calendar
  page cannot invite people, but what it changes or deletes is told to those
  who are invited already (`scheduling::from_the_page`).
* The inbox stays empty: the server has already entered what would lie there.
* Answers that come back by mail, rooms and other resources, and out-of-office
  dates.
