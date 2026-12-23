---
type: Decision
title: Clients are answered in the account's language
description: The chosen language comes over; the names Nextcloud gives to its own calendars and address books are translated on the way out.
tags: [compatibility, importer, caldav, carddav]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T02:55:00Z" }
sources:
  - id: language
    resource: ../../../src/inplace/language.rs
    title: Language of an account
---

# Context

Nextcloud stores `Personal`, `Contact birthdays` and `Contacts` in its
database and shows a German `Persönlich`, `Geburtstage von Kontakten` and
`Kontakte`. The layer answered the stored names, so a phone's calendars would
have been renamed by the move.

# Measured on 35.0.4

* The language is the one the person chose, or else the first in
  `Accept-Language` it has, by order, not by `q`. `de-AT` gets `de`.
* Translated are the calendar `personal`, the address book `contacts` and the
  generated collections, each only while it has its original name. Another
  collection called `Personal`, or one shared by somebody else, is not.
* `cloud/user` says the language (`de`, `zh_TW`).

# Decision

The same. The choice is upstream's `auth.users.preferred_locale`, which also
decides the language of Enoiko's pages and mails; the importer sets it from
`core/lang`. The translated names are the reference's answers, in
`src/inplace/names.tsv`.

# Consequences

* Enoiko tells only Chinese apart by region: `de_DE` becomes `de`, `pt_BR`
  becomes `pt` and gets Portugal's names.
* A language Enoiko's pages do not have is kept for clients; the pages show
  the server's default.
* Enoiko's own calendar page shows the stored name.
* The region (`core/locale`), which only formats dates and numbers, does not
  come over; `cloud/user` answers it empty.
