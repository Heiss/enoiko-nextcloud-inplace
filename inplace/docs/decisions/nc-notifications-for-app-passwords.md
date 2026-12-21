---
type: Decision
title: App passwords reach the caller's own notifications
description: The Nextcloud OCS notifications endpoints are scopeless in the fork, so app passwords can list notifications and register push, as in Nextcloud.
tags: [notifications, authorization, compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-21T22:40:00Z" }
---

# Context

Nextcloud clients authenticate with app passwords. Upstream Enoiko gives
app passwords the scopes `files`, `calendar`, `contacts` and `sharing:ro`,
and withholds `account` on purpose. It declared the Nextcloud OCS
notifications endpoints (`GET …/api/v2/notifications`, `POST …/api/v2/push`)
with `account`, so every client got 403 where Nextcloud 35.0.4 answers
200. The desktop tray and the Android push setup depend on them.

# Decision

The person decided on 2026-12-21 that notifications must work for app
passwords, to be Nextcloud compatible. The two OCS endpoints are
declared scopeless (seam in `interfaces/api/policy_declarations.rs`), like
the OCS self-probe `cloud/user`. They only ever touch the caller's own
inbox and push registration.

Not changed: the app-password ceiling itself (no `account` scope, so no
profile or credential operations), and upstream's native
`/api/notifications`, which stays `account`-gated.

Alternative considered: add `account` to the app-password ceiling.
Rejected: it would also open the caller's profile and every other
`account` operation to a sync credential, which is more than the clients
need.

# Consequences

`notifications.list` matches. A credential narrowed to calendar or
contacts can read its owner's notifications too; that reveals nothing the
owner's other clients do not already show.
