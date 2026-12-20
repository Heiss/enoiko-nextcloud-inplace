---
type: Decision
title: Nextcloud 35.0.4 is the specification
description: What "drop-in replacement" means, and which reference instance settles a disagreement about behaviour.
tags: [nextcloud, compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-20T14:00:00Z" }
sources:
  - id: nc-server
    resource: https://github.com/nextcloud/server/tree/v35.0.4
    title: Nextcloud server v35.0.4
  - id: nc-image
    resource: https://hub.docker.com/_/nextcloud
    title: Official Nextcloud Docker image (pinned by digest in nc-reference.sh)
---

# Decision

Enoiko replaces a Nextcloud server **in place**: same hostname, same
accounts, same app passwords, same file ids. A user notices nothing but
the web UI. Clients (desktop sync, Android/iOS Files, Notes, DAVx5, iOS
accounts, Thunderbird) keep their settings.

Where Enoiko and Nextcloud disagree on behaviour a client can observe,
**Nextcloud 35.0.4 is right**[^nc-server] — including where Nextcloud
deviates from an RFC, because clients are tuned to it. The exception is
resilience and security (Enoiko's VISION.md axes): Enoiko may refuse
something Nextcloud allows when allowing it risks data or access; that
difference is then recorded as a known gap with its reason.

The reference instance is the official image, pinned by digest,[^nc-image]
with the app set a typical self-hosted instance runs: the shipped apps
minus `office`, `firstrunwizard` and `nextcloud_announcements`, plus Notes, Calendar and Contacts
from their pinned GitHub releases (`inplace/tests/nc-compat/nc-reference.sh`).
It is generic on purpose: the layer must be a drop-in for any Nextcloud
with that app set, not for one installation.

# Consequences

* Changing the reference version is a spec change: bump the pins and
  re-record `golden/` in one commit, and review the golden diff.
* Usernames keep Nextcloud's case. Enoiko lowercases on ingest
  (upstream `docs/plan/username-lowercase.md`), which breaks every client
  whose uid has a capital letter: it builds `/remote.php/dav/files/Alice/`
  and Enoiko answers for `alice`. The suite runs every scenario as a
  mixed-case account to measure exactly this.

[^nc-server]: Nextcloud server v35.0.4
[^nc-image]: Official Nextcloud Docker image
