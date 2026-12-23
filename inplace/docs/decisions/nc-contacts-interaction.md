---
type: Decision
title: Sharing fills "Recently contacted", like Nextcloud's contactsinteraction
description: Share recipients become cards in the sharer's Recently contacted book, kept seven days after the last contact.
tags: [compatibility, clients]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-23T06:00:00Z" }
---

# Context

Nextcloud's contactsinteraction app adds the people a user shares with to
the address book "Recently contacted", which phones sync like any other
book. The layer listed that book but it always stayed empty.

Measured on the reference (`test_contacts_interaction.py`): a share with an
account adds a vCard 4.0 card with `FN` (display name),
`CATEGORIES:Recently contacted` and `CLOUD:<uid>@<server>`; a share by mail
adds one with `EMAIL`. The owner may read the book and remove cards, not
write to it.

# Decision

* Triggers (layer schema step 25) queue every new account grant from one
  account to another and every new mail share, whichever door created it;
  a worker turns the queue into cards in a real address book of the
  owner's, mapped to Nextcloud's URI, so syncing, ETags and removal work
  like any book. The importer sets `inplace.importing` while it moves old
  shares in, so they contact nobody.
* A person already in one of the owner's own books is not added; one
  already in "Recently contacted" is marked as contacted again. Cards not
  contacted for seven days are removed daily (Nextcloud's cleanup job).
* The book answers Nextcloud's privileges (read, unbind); writes other than
  removing a card are refused with 403.
* Found on the way: a `PROPFIND` asking for `address-data` was answered
  with upstream's reduced card in every book. It now carries the stored
  card, as `GET` and `REPORT` do ([vCards as written](nc-vcards-as-written.md)).
