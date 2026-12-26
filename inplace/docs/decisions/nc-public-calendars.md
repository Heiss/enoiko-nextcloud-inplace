---
type: Decision
title: Calendars are published by link, and exported as one file
description: The publish calls of Nextcloud's calendar programs, public-calendars over DAV, a plain page at the old address, and ?export.
tags: [caldav, sharing, compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T15:10:00Z" }
sources:
  - id: public
    resource: ../../../src/inplace/dav/public_calendars.rs
    title: Published calendars
  - id: page
    resource: ../../../src/inplace/dav/calendar_page.rs
    title: The page
---

# Context

Links to published calendars are subscribed to by people without an account,
and embedded in other sites. After the move they must keep working.

# Measured on 35.0.4

* `POST` of `cs:publish-calendar` on the calendar answers 202,
  `cs:unpublish-calendar` 200. Publishing again keeps the link; after
  unpublishing the next link is a new one. A recipient gets 404.
* The link is the property `cs:publish-url`, seen by the owner only:
  `/remote.php/dav/public-calendars/<token>`. There the calendar can be read
  over CalDAV without signing in, and with `?export` as one file.
* `?export` works on every calendar and address book of an account.
* Visitors see private and confidential events as
  [readers do](nc-event-privacy.md).
* The page for people is `/apps/calendar/p/<token>`, for other sites
  `/apps/calendar/embed/<token>`.

# Decision

The calls as measured. The tokens live in `inplace.nc_public_calendars`
(layer schema step 216); `store` takes one over, for the importer. Every
request looks the token up again and reads as the calendar's owner with a
visitor's eyes, so a withdrawn link ends at once.

The page is a list of the coming events, made by the server without scripts.
Nextcloud shows its Calendar app there; Enoiko's calendar page needs an
account.

# Not supported

* `?export` with `accept=jcal`, `expand`, `start`, `end` and `componentType`:
  the whole calendar is answered as iCalendar.
* Sharing a calendar by `POST` of `oc:share`, and sending the link by mail
  with `oc:invite`. Calendars are shared on Enoiko's own page, which calendar
  programs do not notice.
* A switch to publish calendars on Enoiko's own page.
