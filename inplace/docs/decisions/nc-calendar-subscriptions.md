---
type: Decision
title: A subscribed web calendar is an Enoiko calendar the server keeps up to date
description: Clients create calendars, task lists and webcal subscriptions over /remote.php/dav; the server fetches feeds from public addresses only.
tags: [calendar, compatibility, security]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-22T07:00:00Z" }
---

# Context

Nextcloud accounts subscribe to calendars on other servers, such as
public holidays (`oc_calendarsubscriptions`). Enoiko had no place for
them. No client could create a calendar or a task list below
`/remote.php/dav/calendars/<uid>/` either: any new name was a 404.

# Decision

`MKCALENDAR` and extended `MKCOL` create calendars
(`src/inplace/dav/webcal.rs`). What a calendar is for (events, tasks) is
kept, so a task list does not turn up among the calendars.

A subscription is an Enoiko calendar plus a row in
`inplace.nc_subscriptions` (layer schema step 105). Its events are in that
calendar, so Enoiko's own interface shows them without knowing about
subscriptions. Towards Nextcloud clients it behaves as measured on the
35.0.4 reference:

* Most clients see a `cs:subscribed` collection with its source and fetch
  the source themselves. It lists no events.
* Clients that send `X-NC-CalDAV-Webcal-Caching: On`, and Evolution and
  KDE by their name, see a read-only calendar with the events.
* Objects cannot be written either way (403).

`src/inplace/subscriptions.rs` refreshes at the subscription's rate, once
a day by default, never more often than every 15 minutes. It writes only
what changed, so clients sync little. A failed or damaged download changes
nothing: the events of the last good one stay. Alarms, tasks and
attachments are left out unless the subscription says otherwise, as in
Nextcloud.

# Security

The server fetches an address an account chose. To keep that from being a
way into the server's own network, it connects only to public addresses.
The check is in the resolver the connection uses, so a name cannot be
pointed elsewhere between check and use, and every redirect is checked
again. No proxy is used, since it would resolve names itself. A download
ends at 32 MiB or 60 seconds. The log never has the address, which often
holds a secret token.

An operator with feeds on the local network sets
`ENOIKO_NEXTCLOUD_ALLOW_LOCAL_FEEDS=true`, the counterpart of Nextcloud's
`allow_local_remote_servers`. Like that setting it opens the local network
to every account.

External accounts cannot create calendars here, as on Enoiko's own CalDAV
routes. The refusal writes a `calendar.create_rejected` audit line.

# Known limits

* Enoiko's own interface lets the owner edit events of a subscription. An
  edit lasts until that event changes in the feed.
* Journals (`VJOURNAL`) are not offered; Enoiko has no place for them.
