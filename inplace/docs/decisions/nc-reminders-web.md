---
type: Decision
title: Reminders are set in Enoiko's web interface as in Nextcloud's
description: "Set reminder" in the context menu with Nextcloud's presets, over a small REST API on the same table.
tags: [compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T00:35:00Z" }
---

# Context

The apps set reminders through Nextcloud's API
([decision](nc-file-reminders.md)), but whoever used Nextcloud in the browser
had no way to set, see or clear one after the move.

Nextcloud's context menu, measured in the browser with the clock set to
different days:

| offered | when | shown |
|---|---|---|
| Later today | 18:00 | before 18:00 |
| Tomorrow | 8:00 | always |
| This weekend | Saturday 8:00 | Monday to Thursday |
| Next week | Monday 8:00 | not on Sunday |
| Custom reminder | any date and time | always |

# Decision

* "Set reminder" in the context menu of files and folders opens a dialog
  with the same presets, a custom time, and the reminder there is, which can
  be cleared (`frontend/src/lib/inplace/ReminderDialog.svelte`).
* `GET`, `PUT` and `DELETE /api/nextcloud/reminders/{file|folder}/<id>`
  (`src/inplace/file_api.rs`) work on `inplace.nc_reminders`, so the apps and
  the browser see one and the same reminder. Being able to read the file is
  enough, as in Nextcloud.
* The entry is there when the Nextcloud side is switched on; the reminders
  hang on its file numbers.

# Differences that stay

* A dialog where Nextcloud has a submenu.
* The list does not mark files that have a reminder.
