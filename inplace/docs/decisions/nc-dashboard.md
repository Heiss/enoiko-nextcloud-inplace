---
type: Decision
title: Dashboard API with the widgets the layer can fill
description: widgets, widget-items v1/v2, layout and statuses as measured; activity, favourites and statuses widgets.
tags: [compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-22T21:40:00Z" }
---

# Context

The Android app's home-screen widget and the desktop client read the
dashboard API (`/ocs/v2.php/apps/dashboard/api/…`); the web dashboard
stores its layout there. Upstream answered 404, so the widget picker
stayed empty.

Measured on the reference (35.0.4):

* `v1/widgets` lists each widget with `id`, `title`, `order`,
  `icon_class`, `icon_url`, `widget_url`, `item_icons_round`,
  `item_api_versions`, `reload_interval` and, when it has any, `buttons`.
* `v1/widget-items` answers a bare list per widget; `v2/widget-items`
  answers `{items, emptyContentMessage, halfEmptyContentMessage}`. An item
  is `{subtitle, title, link, iconUrl, overlayIconUrl, sinceId}`. The
  query is PHP's: `widgets[]=…`, `sinceIds[<widget>]=…`, `limit` (7,
  at most 30). Without `widgets[]` the account's layout decides. A
  widget without a v1 API is left out of v1; no widget at all is `[]`.
* `activity`: activities by others, subtitle a time span ("3 hours
  ago"); v1 icon is the activity's icon, v2 icon the actor's avatar with
  the activity's icon as overlay; `sinceId` the activity id.
* `files-favorites` (v2 only): name, link `/f/<fileid>`, a preview for
  files and the folder icon for folders, `sinceId` "0".
* `user_status`: others' recently chosen statuses (a message, an icon,
  or a status other than online, away, offline), newest first by when
  they set it; subtitle `"<icon> <message>, <time span>"`, link
  `/u/<uid>`, `sinceId` that time.
* `calendar` ("Upcoming events", order 2, v1 and v2, reload 600): every
  enabled calendar searched for the next 14 days; per event its first
  occurrence starting now or later and not `STATUS:CANCELLED` (a
  running event is left out, a series shows its next instance); sorted
  by start; subtitle a time span, link
  `/apps/calendar/?objectId=<uid>`, icon a 32×32 SVG square in the
  calendar colour (`#0082c9` unless 3 or 6 hex digits), `sinceId` the
  start. `sinceId` in the request is ignored. v2: "No upcoming events"
  when empty, "No more events today" when the first item starts
  tomorrow or later.
* `notes` (order 30, v1 only): favourites first, then by modification;
  subtitle the excerpt (Markdown marks and the leading title removed,
  100 characters, line breaks as em spaces), link
  `/apps/notes/note/<id>`, the star icon for favourites, `sinceId` the
  modification time. Buttons: "Create new note", and "More notes" when
  there are more than seven.
* Time spans are PHP's `formatTimeSpan`: hours and minutes within a
  day, beyond that whole calendar days ("in 2 days" for an all-day
  event two dates ahead in the evening).
* `v3/layout` and `v3/statuses` read and store two lists per account;
  the default layout is `recommendations,spreed,mail,calendar`.

# Decision

* `src/inplace/dashboard.rs` serves all of it for the widgets the
  layer can fill (`activity`, `calendar`, `files-favorites`, `notes`,
  `user_status`) and lists only those, so an app never offers a widget that stays empty. The
  activity widget reads the layer's activity stream
  (`activity::recent`), the statuses widget `user_status::recent`, the
  notes widget `notes::top`. The calendar widget
  (`src/inplace/upcoming.rs`) reads through
  `CalendarUseCase::get_events_in_range`, which checks the read grant
  per calendar, and expands series with the `rrule` crate from the
  stored VEVENT (`DTSTART` with its zone, `RRULE`, `RDATE`, `EXDATE`),
  overridden instances replaced by their exceptions.
* Layer schema step 21: `inplace.nc_dashboard` (layout, statuses) and
  `nc_user_status.message_at`, kept by a trigger whenever the message,
  its icon or a chosen status changes (not the heartbeat's automatic
  online/away), as Nextcloud's `status_message_timestamp`.
* Items need `files:ro` (they show file names); the widget list, layout
  and statuses are the account's own settings and scopeless.

* The importer takes both lists over. Nextcloud keeps them as `a,b,c` in
  the account's settings (`dashboard`/`layout` and `statuses`).

# Differences that stay

* Widgets of apps the layer does not have (recommendations, Talk, mail,
  teams) are not listed.
* A series whose `TZID` the expander does not know is expanded in UTC
  from its start, which can be an hour off across a daylight-saving
  change. Birthdays are not listed: Enoiko has no birthday calendar.
* Activity titles are the activity API's plain subjects ("bob deleted
  x"), where Nextcloud's widget shows its older "@bob deleted x" form.
* Avatars are linked as `/index.php/avatar/<uid>/<size>`.
* Time spans are in English.
