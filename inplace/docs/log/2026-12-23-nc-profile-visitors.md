---
type: Log Entry
title: Profile pages for visitors
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T03:25:00Z" }
---

* [Profile](../decisions/nc-profile.md): `/u/<uid>` opens without a sign-in, as on Nextcloud, with the fields their owner shows to everyone. `ENOIKO_NEXTCLOUD_PROFILES=false` ends all pages, `ENOIKO_NEXTCLOUD_PROFILES_BY_DEFAULT=false` leaves the choice to each account.
* The layer's cards and pages said "[object Object]" when the server refused something: `errorMessage` now reads the error body the generated client throws.
