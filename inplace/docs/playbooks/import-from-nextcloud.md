---
type: Playbook
title: Move accounts from Nextcloud
description: The whole move in order - import early while Nextcloud runs, try accounts out, a short run at the switch, shares last - and what to do when an account is incomplete.
tags: [importer, migration]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-22T00:20:00Z" }
---

# The order

1. **Days before, Nextcloud in use.** Start Enoiko under another address or
   port. Import [one account](#one-account), try it out, then import
   [the rest](#the-rest). This reads all files and takes as long as copying
   them does. Nobody has to stop working.
2. **The switch.** Stop Nextcloud, but not its database. Stop Enoiko. Then
   bring what changed since:

       enoiko nextcloud import … --all --replace

   Only new and changed files are read; everything else is written again from
   what is already stored. Accounts somebody signed in to in Enoiko are left
   out and named, because `--replace` deletes what was changed there. For the
   ones that were only tried out, run it again with their names:

       enoiko nextcloud import … --user Alice --user bob --replace

3. **[Shares](#shares-groups-and-links-the-last-step)**, once every account
   is done.
4. Start Enoiko under Nextcloud's address. Every client goes on with the app
   password it has: no new sign-in, and desktop clients download nothing
   again. What people changed offline during the switch is uploaded then.

To see beforehand that phones and computers go on without noticing, make a
[trial run](trial-run-with-devices.md) with a test account.

Nextcloud is only read, so until people have worked in Enoiko, going back
means starting it again.

Accounts can also move one after the other, over weeks. Then a person must
stop using Nextcloud when their last import starts, and something in front of
both servers has to send them to the right one
([proposal](../decisions/nc-routing-during-the-move.md)).

# Before

1. Enoiko runs with its own empty database and storage, never Nextcloud's.
2. Set `OXICLOUD_NEXTCLOUD_INSTANCE_ID` to the `instanceid` in Nextcloud's
   `config.php`. The import refuses to start otherwise.
3. The command needs the same environment as the server, read access to
   `config.php` and the data directory, and a connection to Nextcloud's
   database. Where that is reached under another address than `config.php`
   says, set `ENOIKO_NEXTCLOUD_DB_URL` (`mysql://…`, `postgres://…` or
   `sqlite://…`).
   From a container: mount Nextcloud's volume read-only and run as a member of
   its web server's group (33 in Nextcloud's image).
   A database account that may only `SELECT` is enough.
4. Files are copied, never moved or used in place: Enoiko stores content in
   its own form, each content once, so old versions and duplicates share
   space. Plan room for about as much as Nextcloud's data directory holds.
5. With S3 as Nextcloud's primary storage, `config.php` says where the bucket
   is. If that address is only valid inside Nextcloud's container, set the
   `OBJECTSTORE_S3_…` variables of Nextcloud's image for the import, all of
   them: they replace what `config.php` says.

# One account

    enoiko nextcloud check  --config /nc/config/config.php --data-dir /nc/data
    enoiko nextcloud import --config /nc/config/config.php --data-dir /nc/data --user Alice

`check` lists every account and whether it can come over. `import` prints
what arrived, *notes* (things Enoiko has no place for yet; the whole list is in a
[decision](../decisions/importer-leaves-behind.md)) and *problems*.

While it copies files it says every 30 seconds how far it is. On a test
machine with four cores a generated account of 100,000 files and 20,000 old
versions, 6 GB together, took five minutes and up to 550 MB of memory; the run
at the switch, with nothing changed, took about as long, because it writes
every entry again. With large files the disks decide.

What changes in Nextcloud after the start of the import comes over when the
account is imported again (`--replace`).

# When it is incomplete

The account stays switched off. Fix what the PROBLEM lines name and run the
same command again; content already copied is not read a second time. That is
also the way on after a crash, a power cut or Ctrl-C.

While Nextcloud is in use, a file may change just as it is read ("changed
while it was read"). The run at the switch takes care of it.

# Start over

    enoiko nextcloud import … --user Alice --replace

**This deletes the Enoiko account first, with everything changed in it since
the last import.** Run `enoiko nextcloud shares` again: it brings
back what connects the account with others, such as shares, comments' read
marks and reminders. Restart the server afterwards. It remembers sign-ins for up
to five minutes and until then looks for the files of the deleted account.

# The rest

    enoiko nextcloud import … --all
    enoiko nextcloud status

`--all` skips accounts that are done, unless with `--replace`; then it leaves
out only those used in Enoiko since. An account deleted in Nextcloud after its
import is named, and stays until you delete it in Enoiko. `status --user Alice` prints the
stored report.

# Shares, groups and links: the last step

    enoiko nextcloud shares --config /nc/config/config.php --data-dir /nc/data

Brings what connects the imported accounts, and says which accounts the rest
waits for. Run it again after those. It imports each share once, so what users
change in Enoiko stays. What it leaves out and why:
[decision](../decisions/importer-shares-last.md).

# Rules that tag files or run commands

The rules for everybody come with the first import, an account's own with the
account, and those that ask for a group with the last step. A rule for
everybody that is changed in Nextcloud after that stays here as it was: change
it here too, or delete it here and make it again
([why](../decisions/nc-flow.md)).

Rules that run a command (`workflow_script`) come over too, but do nothing
until the server is started with `ENOIKO_NEXTCLOUD_FLOW_SCRIPTS=true` and has
the programs they name; the importer says how many there are
([how](../decisions/nc-flow-scripts.md)).

# Subscribed web calendars

Only the address and the settings come over. The server fetches the events
itself once it runs. For calendars on the local network, start it with
`ENOIKO_NEXTCLOUD_ALLOW_LOCAL_FEEDS=true`; without that they stay empty
([why](../decisions/nc-calendar-subscriptions.md)).

# Paperless

Address and token come over. If Paperless runs on the local network, start the
server with `ENOIKO_NEXTCLOUD_ALLOW_LOCAL_REMOTE_SERVERS=true`, as Nextcloud
needed its `allow_local_remote_servers`; the importer says so
([why](../decisions/nc-paperless.md)).

# Two-factor sign-in and OAuth2 clients

Both come over: the authenticator app and the printed backup codes go on
working, and integrations refresh their access as before. Enoiko encrypts the
TOTP secrets with a key made from `ENOIKO_TOTP_KEY`, or from the JWT secret if
that is not set. The import and the server must see the same value, and it
must not change later: then no authenticator code would match any more
([why](../decisions/nc-totp.md)).

A second factor Enoiko does not have, such as a security key, is named in the
report. That account signs in without it.

# Single sign-on (`user_oidc`)

People land in the account they had. The first import also takes the identity
provider's settings over, unless Enoiko has some; restart the server after it.
Enoiko then uses Nextcloud's callback address `/apps/user_oidc/code`, so under
Nextcloud's host name nothing changes at the provider. Two cases need a hand:

* While Enoiko is tried out under another address, the provider must allow
  that address's callback too.
* If Nextcloud runs without pretty URLs, set `OXICLOUD_OIDC_REDIRECT_URI` to
  `https://<host>/index.php/apps/user_oidc/code`.

Who has not been imported yet is told so at the sign-in and gets no account
([why](../decisions/nc-oidc-sign-in.md)).

# Test it

    just inplace nc-import            # reuses the prepared Nextcloud
    just inplace nc-import --reseed   # builds it from scratch
    just inplace nc-import rehearsal  # the whole move, in the order above
    just inplace nc-import bulk --files 100000   # speed, memory, being killed
