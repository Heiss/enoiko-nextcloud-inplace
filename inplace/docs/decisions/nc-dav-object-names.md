---
type: Decision
title: Calendar objects and cards keep the name the client gave them
description: A PUT under a name other than the UID's is answered under that name, as Nextcloud does.
tags: [compatibility, clients, resilience]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-23T07:10:00Z" }
---

# Context

CalDAV and CardDAV let the client choose an object's name, and Nextcloud
keeps it. Thunderbird, iOS and DAVx5 often PUT `<random>.ics` with a
different UID inside. Upstream files every object as `<UID>.ics` /
`<UID>.vcf` and ignores the name: after a 201 the object was 404 by its
name, a DELETE by that name failed, and the next sync showed it under the
UID's name, so the client saw a new object beside the one it wrote.

# Decision

* The layer translates in `delegate::forward`
  (`src/inplace/dav/names.rs`): a PUT whose name differs from the UID's
  records the pair (layer schema step 26) and goes to the UID's object;
  GET, HEAD, DELETE, PROPFIND and PROPPATCH by that name do too; a multiget
  naming it is translated; every href in an answer carries the client's
  name. A DELETE forgets the pair.
* Only UIDs of the characters names are made of are translated; for others
  the behaviour stays upstream's.
* Stored cards and calendar headers follow the client's name.
* Pinned by `test_dav_object_names.py` (event, task, card) on both
  targets.
