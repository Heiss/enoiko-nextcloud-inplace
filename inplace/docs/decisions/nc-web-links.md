---
type: Decision
title: Nextcloud's web addresses of files lead into the web client
description: /index.php/f/<id>, /apps/files/?dir= and the avatar variants answer after the move instead of 404.
tags: [compatibility, clients]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-23T03:30:00Z" }
---

# Context

People keep Nextcloud's internal links (`/index.php/f/<id>`); the desktop
client opens them for "Open in browser" and the iOS app copies them; the
activity stream links folders as `/apps/files/?dir=<path>`, and since
Nextcloud 28 the Files app's address is `/apps/files/files/<id>?dir=…`.
Enoiko answered all of them 404. Nextcloud also serves avatars at
`/avatar/<user>/<size>` and a `/dark` variant of both addresses; Enoiko
served only `/index.php/avatar/<user>/<size>`.

# Decision

* The file addresses redirect, without looking anything up, to the web
  client's `/nextcloud/open` page, carrying only `fileid`, `dir` and
  `openfile`. The page asks `GET /api/auth/nextcloud/locate` (files:ro)
  where the item is, with the caller's permissions, and opens its folder,
  with the file in the viewer. An item the caller may not see is not
  found. Nextcloud's file numbers survive the import, so old links keep
  working.
* The avatar addresses answer upstream's picture, with upstream's
  authentication and scope (none). Upstream draws no dark variant.
* Pinned by `test_web_links.py` (redirects and lookup on Enoiko, avatars on
  both targets) and `ncOpen.test.ts`.
