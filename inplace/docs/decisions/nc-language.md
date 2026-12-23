---
type: Decision
title: Clients are answered in the account's language
description: The chosen language comes over; activities, notifications, the dashboard and the names of Nextcloud's own calendars are worded in it.
tags: [compatibility, importer, caldav, carddav]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T02:55:00Z" }
sources:
  - id: language
    resource: ../../../src/inplace/language.rs
    title: Language of an account
---

# Context

Nextcloud words activities, notifications, predefined online statuses, the
dashboard and what it says about people in the account's language; the layer did so in English only.
It also stores `Personal`, `Contact birthdays` and `Contacts` in its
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
* `de` says "du" and `de_DE` says "Sie"; a phone's `de-DE` gets the latter.
* Numbers have the plural forms of the language ("через 2 дня", "через 5 дней").
* The card at a name writes the time of day the way of the language ("4:31 PM",
  "16:31", "16.31").
* A push is worded in the language the account chose, else in English.

# Decision

The same. The choice is upstream's `auth.users.preferred_locale`, which also
decides the language of Enoiko's pages and mails; the importer sets it from
`core/lang`. It holds no region except for Chinese, so the importer keeps
Nextcloud's code in `inplace.nc_languages`, which counts until the person
chooses another language in Enoiko.

The translations are the reference's answers: the collections' names in
`src/inplace/names.tsv`, the sentences in `src/inplace/phrases.json`. They
were read from its API once per language, the time spans for every number the
widgets can show. A sentence of the layer that Nextcloud does not have stays
English, and so does one whose translation lost a placeholder.
`test_language.py` compares the table with the reference.

# Consequences

* After a new Nextcloud version the test says which sentences changed.
* A language Enoiko's pages do not have is kept for clients; the pages show
  the server's default.
* Enoiko's own calendar page shows the stored name.
* The region (`core/locale`), which only formats dates and numbers, does not
  come over; `cloud/user` answers it empty.
