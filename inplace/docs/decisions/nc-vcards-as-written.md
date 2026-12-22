---
type: Decision
title: Contacts are read back as they were written
description: The Nextcloud DAV front answers with the vCard the client stored, converted to 3.0 when 4.0 was not asked for, instead of one rebuilt from columns.
tags: [carddav, compatibility, data-loss]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-22T00:47:00Z" }
---

# Context

Upstream stores the vCard a client sends, but answers with one rebuilt from
the columns it indexes. `PHOTO`, `BDAY`, `CATEGORIES`, second labels and
every `X-` property were missing from the answer. A phone that saved such a
contact again deleted them for good. Editing a contact over the REST API
replaced the stored card by the reduced one.

# Decision

* `GET` and `REPORT` on `/remote.php/dav/addressbooks/` answer with the
  stored card (`src/inplace/dav/vcard.rs`). Upstream still selects the
  contacts, checks access and sets the ETag.
* As in Nextcloud, a vCard 4.0 is converted to 3.0 unless the client asks
  for 4.0, by the same rules (sabre/vobject `VCardConverter`).
* An edit through the REST API carries over what the editor does not know
  (one seam in `contact_service.rs`).

# Consequences

* A stored 3.0 card is answered as 3.0 even when 4.0 was asked for.
  Nextcloud converts it; clients read the version from the card.
* The native `/carddav/` surface still answers with upstream's card.
* Deleting a birthday or nickname through the REST API is not possible:
  upstream's columns cannot tell "deleted" from "never read". Clients can.
