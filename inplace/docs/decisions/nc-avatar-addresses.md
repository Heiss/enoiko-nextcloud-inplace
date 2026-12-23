---
type: Decision
title: Avatars answer at Nextcloud's other addresses
description: /avatar/<user>/<size> and the /dark variants answer upstream's picture instead of 404.
tags: [compatibility, clients]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-23T05:00:00Z" }
---

# Context

Nextcloud serves avatars at `/index.php/avatar/<user>/<size>`, at
`/avatar/<user>/<size>`, and a `/dark` variant of both, which the web
client and the apps ask for in dark mode. Upstream Enoiko served only the
first; the others were 404, so the picture fell back to initials.

# Decision

The other addresses answer upstream's picture with upstream's
authentication and scope (none) (`src/inplace/avatars.rs`). Upstream draws
no dark variant, so it is the same picture. Pinned by `test_avatars.py`
on both targets.
