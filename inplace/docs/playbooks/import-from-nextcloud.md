---
type: Playbook
title: Move accounts from Nextcloud
description: Check, import and try out accounts one by one with enoiko nextcloud, then their shares, and what to do when one is incomplete.
tags: [importer, migration]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-22T00:20:00Z" }
---

# Before

1. Enoiko runs with its own empty database and storage, never Nextcloud's.
2. Set `OXICLOUD_NEXTCLOUD_INSTANCE_ID` to the `instanceid` in Nextcloud's
   `config.php`. The import refuses to start otherwise.
3. The command needs the same environment as the server, read access to
   `config.php` and the data directory, and a connection to Nextcloud's
   database. Where that is reached under another address than `config.php`
   says, set `ENOIKO_NEXTCLOUD_DB_URL` (`mysql://…`, `postgres://…` or
   `sqlite://…`).
4. With S3 as Nextcloud's primary storage, `config.php` says where the bucket
   is. If that address is only valid inside Nextcloud's container, set the
   `OBJECTSTORE_S3_…` variables of Nextcloud's image for the import, all of
   them: they replace what `config.php` says.

# One account

    enoiko nextcloud check  --config /nc/config/config.php --data-dir /nc/data
    enoiko nextcloud import --config /nc/config/config.php --data-dir /nc/data --user Alice

`check` lists every account and whether it can come over. `import` prints
what arrived, *notes* (things Enoiko has no place for yet) and *problems*.

The user should not change anything in Nextcloud from the start of the
import on: later changes there are not carried over.

# When it is incomplete

The account stays switched off. Fix what the PROBLEM lines name and run the
same command again; content already copied is not read a second time.

# Start over

    enoiko nextcloud import … --user Alice --replace

**This deletes the Enoiko account first, with everything changed in it since
the last import.** Restart the server afterwards. It remembers sign-ins for up
to five minutes and until then looks for the files of the deleted account.

# The rest

    enoiko nextcloud import … --all
    enoiko nextcloud status

`--all` skips accounts that are done. `status --user Alice` prints the
stored report.

# Shares, groups and links: the last step

    enoiko nextcloud shares --config /nc/config/config.php --data-dir /nc/data

Brings what connects the imported accounts, and says which accounts the rest
waits for. Run it again after those. It imports each share once, so what users
change in Enoiko stays. What it leaves out and why:
[decision](../decisions/importer-shares-last.md).

# Subscribed web calendars

Only the address and the settings come over. The server fetches the events
itself once it runs. For calendars on the local network, start it with
`ENOIKO_NEXTCLOUD_ALLOW_LOCAL_FEEDS=true`; without that they stay empty
([why](../decisions/nc-calendar-subscriptions.md)).

# Two-factor sign-in and OAuth2 clients

Both come over: the authenticator app and the printed backup codes go on
working, and integrations refresh their access as before. Enoiko encrypts the
TOTP secrets with a key made from `ENOIKO_TOTP_KEY`, or from the JWT secret if
that is not set. The import and the server must see the same value, and it
must not change later: then no authenticator code would match any more
([why](../decisions/nc-totp.md)).

A second factor Enoiko does not have, such as a security key, is named in the
report. That account signs in without it.

# Test it

    just inplace nc-import            # reuses the prepared Nextcloud
    just inplace nc-import --reseed   # builds it from scratch
