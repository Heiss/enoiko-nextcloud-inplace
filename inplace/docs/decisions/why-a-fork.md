---
type: Decision
title: This is a fork, not a branch waiting to be merged back
description: Why the in-place layer is carried as a fork of Enoiko and is not proposed upstream as a whole - the two projects draw the scope line in different places.
tags: [upstream, scope]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-21T00:40:00Z" }
sources:
  - id: upstream-readme
    resource: https://github.com/Enoiko/enoiko/blob/main/README.md
    title: Enoiko README, "Why People Try Enoiko"
  - id: upstream-vision
    resource: https://github.com/Enoiko/enoiko/blob/main/VISION.md
    title: Enoiko VISION.md
---

# Context

Upstream states its scope plainly:[^upstream-readme]

> Enoiko is not trying to mirror the full plugin ecosystem of Nextcloud.
> It is designed for a smaller stack, fast startup, and standards-based
> interoperability.

That is a sound line for Enoiko, and this fork does not argue with it.
But it is exactly the line this fork has to cross. Replacing a Nextcloud
server *in place* means that Nextcloud's own clients — desktop sync,
Files on Android and iOS, Notes, Photos, Tasks, DAV account setups — keep
working with their existing settings and logins. Those clients do not
speak "standards" in the abstract; they speak Nextcloud's dialect of
them, and several of the apps they talk to are Nextcloud plugins, not
standards at all (the Notes API, the OCS share and notification APIs,
`/remote.php/dav` paths, Login Flow v2).

# Decision

This repository is an **opinionated Nextcloud**, built on Enoiko:

* **Same goals as upstream where they agree:** a small stack, fast
  startup, no PHP, Enoiko's resilience and security axes
  (VISION.md)[^upstream-vision] unchanged.
* **A wider interoperability band:** standards *and* the Nextcloud APIs
  real clients depend on, answered the way Nextcloud 35.0.4 answers them
  (see [Nextcloud 35.0.4 is the specification](nextcloud-35-is-the-spec.md)).
* **Every official Nextcloud client as the target:** the desktop client
  and the official Android and iOS apps (Files, Notes, Photos, …) work
  against this server with their existing settings and logins. That makes
  the fork the way to opt out of PHP without touching a client. It is a
  goal tracked by the [compatibility baseline](../progress/compat-baseline.md),
  not a claim about today.
* **A chosen subset of the plugin ecosystem, built into the source:** the
  apps a basic but feature-rich Nextcloud runs — files with versions,
  trash and sharing, calendar, contacts and tasks, notes, photos,
  notifications, the auth apps (app passwords, OAuth2, TOTP) — are pulled
  into the server code as first-class features. There is no plugin
  runtime, and not every Nextcloud app or idea gets merged: an app gets in
  when a client people actually use depends on it, and it is judged on the
  same four axes as everything else.

Because upstream has explicitly declined that scope, the fork as a whole
**cannot be merged back** into Enoiko: the Nextcloud-specific surface is
the point of this repository and outside the point of that one.

# Consequences

* The fork stays a layer on upstream
  ([overlay decision](overlay-on-upstream.md)) and keeps merging upstream
  ([merge with rerere](upstream-merge-with-rerere.md)), so it gets every
  Enoiko improvement without carrying it.
* Individual changes that are *not* Nextcloud-specific — a bug fix in a
  shared handler, a generic DAV correctness fix — are still offered
  upstream. Each one accepted there removes a seam here.
* The top-level `README.md` says in one short notice that this is a fork
  and links here; the rest of the README stays upstream's
  ([seam registry](../progress/seams.md)).

# Rejected alternatives

* **Contributing the Nextcloud compatibility upstream as a whole** —
  contradicts upstream's stated scope; it would be a permanent review
  burden there and would never be accepted in full.
* **A plugin runtime that loads Nextcloud apps** — re-introduces the
  stack (PHP, app store, per-app migrations) this project exists to
  remove, and the attack surface that comes with it.
* **Mirroring every Nextcloud app** — trades away fast startup and a
  small stack for features few installations use.

[^upstream-readme]: Enoiko README, "Why People Try Enoiko"
[^upstream-vision]: Enoiko VISION.md
