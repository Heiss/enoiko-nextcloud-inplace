---
type: Decision
title: Online status in the layer, as Nextcloud's user_status app
description: The user_status OCS API (heartbeat, status, messages, others' status), as measured.
tags: [compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-22T17:50:00Z" }
---

# Context

The desktop client's tray menu and the phones' account screen show and set
an online status and a status message, and the clients send a heartbeat
while they run. Upstream has no status; the API answered 404.

Measured on the reference (35.0.4):

* `PUT heartbeat` with `online` or `away`: 200 with the status; with a
  chosen do-not-disturb (or invisible, busy): 204, the status stays;
  any other value: 400.
* `PUT user_status/status`: online, away, dnd, busy, invisible, offline;
  anything else 400 `Status-type "x" is not supported`.
* `PUT user_status/message/custom` (`statusIcon`, `message` at most 80
  characters, `clearAt` in the future) and `…/message/predefined`
  (`messageId` from six predefined ones); `DELETE user_status/message`
  answers `[]`.
* Others (`statuses`, `statuses/{uid}`) see a predefined message spelled
  out, `invisible` as `offline`; no status is 404.

# Decision

* `src/inplace/user_status.rs` over `inplace.nc_user_status` (layer schema
  step 18). An automatic status not renewed by a heartbeat for 15 minutes
  reads `offline` to others, as Nextcloud's own threshold does; a message
  past its `clearAt` is gone when read.
* Scopeless, like the notifications (`nc-notifications-for-app-passwords.md`):
  a client's app password must reach it. Only internal accounts see
  other people's status, so a guest learns nothing about who is here.
* Capability `user_status` with `restore: false`: reverting to a backed-up
  status is not offered. `weather_status` stays absent.

# Consequences

Pinned by `test_user_status.py` on both targets and unit tests in
`src/inplace/user_status.rs`. The importer carries `oc_user_status`
over into the table (`src/inplace/import/account.rs`).
