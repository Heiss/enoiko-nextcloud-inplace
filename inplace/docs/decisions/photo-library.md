---
type: Decision
title: The photo page has an archive, chosen folders and this day in earlier years
description: What Nextcloud's Photos and Immich have beside the timeline, kept in the layer's tables until upstream ships its own.
tags: [photos, web]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T11:00:00Z" }
---

# Context

Compared with Nextcloud's Photos and with Immich, the photo page lacked
three things: "On this day", a choice of the folders whose pictures it shows,
and an archive for pictures that should stay in the files but not in the
timeline. Upstream plans the last two
(`docs/plan/photos-archive-and-folder-scope.md`) and has not begun.

# Decision

* `src/inplace/photos/library.rs`, with routes under `/api/photos/`.
* **This day in earlier years** follows Nextcloud's rule as measured: three
  days before to three days after, twenty years back. At most 60 pictures of
  a year are answered.
* **Chosen folders** hold with everything inside them. None chosen means all
  folders, as before. The choice says what the page shows, not what may be
  seen: grants are checked as before.
* **The archive** keeps the content's hash, not the file. A copy of a picture
  put away is therefore away too, and it stays away when the file is moved.
* One SQL condition (`library::shown`) says what is shown. The timeline, the
  map, the people, the search and the strip all use it, so none can forget
  it. Albums show what was put in them, archived or not.
* Nothing of this touches the files, the sync or the apps.

# Consequences

* Two tables of the layer (schema step 212) and three seams in upstream's
  queries, all in the [seam registry](../progress/seams.md).
* When upstream ships its own archive and folder choice, the rows are copied
  into its tables once and the layer's part goes.
* The importer brings Nextcloud's preference `photos`/`photosSourceFolders`,
  a list of paths. Where it was never set, Nextcloud shows `/Photos` only; here
  all folders are shown then, so that pictures the phones upload elsewhere are
  not missing.
