---
type: Decision
title: Nextcloud's links to files lead to Enoiko's pages
description: /f/<file id> is a page of the web interface; /apps/files/… redirects to it or to the matching view.
tags: [compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T00:35:00Z" }
---

# Context

"Copy internal link" in Nextcloud gives `/f/<file id>`. Such links are in
mails, chats, calendar entries and bookmarks, and the importer keeps the
numbers. Enoiko answered 404 to them.

Measured on the reference (35.0.4), signed in:

* `/f/<id>` and `/index.php/f/<id>` redirect to
  `/apps/files/files/<id>?dir=<folder>&openfile=true`, for a folder to
  `?dir=<the folder itself>`, which shows it.
* A number that does not exist, belongs to somebody else or is no number
  opens the files app all the same. Nothing says which of these it was.
* Without a sign-in it goes to the login page and from there on to the file.

# Decision

* `/f/<id>` is a page of Enoiko's web interface
  (`frontend/src/routes/f/[id]`), not a redirect by the server: the
  session is the web interface's, and it already sends to the login page
  and back. The page asks `GET /api/nextcloud/files/<id>` and opens the
  folder, with the file in the viewer, or the folder itself.
* A file shared without its folder leads to "Shared with me". Anything the
  reader may not see leads to their files, as in Nextcloud; the API says 404
  without a reason.
* `/index.php/f/<id>`, `/apps/files/files/<id>` and `?fileid=<id>` are
  redirected to `/f/<id>` by the server (`src/inplace/links.rs`), and
  `/apps/files/?dir=<path>`, which the activity API hands out too, to
  `/f/dir?dir=<path>`. The path is looked up in the reader's Nextcloud tree,
  shared folders included. The views (favourites, recent, trash, shares)
  lead to Enoiko's pages for them.

# Differences that stay

* `openfile=false` and `opendetails=true` are ignored: the file opens.
* In a folder with more files than the page loads at first, the file is
  opened only once it has been loaded.
* The address in the address bar becomes Enoiko's own.
