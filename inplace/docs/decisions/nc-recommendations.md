---
type: Decision
title: Recommended files are what was changed or commented on last
description: The recommendations app's list and its dashboard widget, which were empty and missing.
tags: [compatibility, files]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T11:00:00Z" }
---

# Context

The recommendations app is on by default. Its list answered with nothing,
its capability was missing, and so was its widget, the first in Nextcloud's
own dashboard layout.

Measured on 35.0.4: at most seven entries, newest first, each with a reason:
`recently-edited` with the modification time or `recently-commented` with the
time of the comment. Files in shared folders are among them at the
recipient's path. Hidden files and everything in hidden folders are not. The
widget has only version 1 of the items.

# Decision

* `src/inplace/recommendations.rs` reads the newest of the account's own
  drive through an index (schema step 213), of its incoming shares
  folder by folder, and of the comments on both. What is listed is what the
  account's tree shows, shares it removed excluded.
* `GET …/recommendations` and `…/always` give the same list, since the switch
  between them is one of Nextcloud's web page.
* The dashboard has the widget ([dashboard](nc-dashboard.md)).

# Differences from Nextcloud

* Folders are not recommended. Nextcloud names one whenever something in it
  changed, usually beside the file itself.
* Files in shares from other servers are not among them: only the other
  server knows when they changed.
