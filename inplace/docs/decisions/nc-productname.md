---
type: Decision
title: status.php reports Nextcloud as the product name
description: The fork answers productname "Nextcloud" in status.php, as the reference does; chosen by the person over keeping "Enoiko".
tags: [status, compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-21T09:20:00Z" }
---

# Context

`status.php` is probed by every client on connect. Upstream answers
`productname: "Enoiko"`; Nextcloud 35.0.4 answers `"Nextcloud"`, and the
compatibility suite compares the value exactly.

# Decision

The fork reports `"Nextcloud"`, as the reference does. Alternative
considered: keep `"Enoiko"` and leave `core.status` as an accepted
difference. The person chose the reference's value on 2026-12-21.

# Consequences

Clients show "Nextcloud" for this server. The upstream Hurl assertion on
the name is changed at a registered seam.
