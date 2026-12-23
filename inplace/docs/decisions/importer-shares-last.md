---
type: Decision
title: Shares come last, once, and never with more rights than before
description: How enoiko nextcloud shares brings groups, shares, public links and shared calendars after the accounts - repeatable, and what it leaves out on purpose.
tags: [importer, migration, sharing]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-22T03:00:00Z" }
---

# Context

The person wants shares and other state between accounts as a separate last
step, after [the accounts](importer-runs-per-account.md). Accounts arrive one
by one, so at any time some shares have only one end in Enoiko.

# Decision

**Command.** `enoiko nextcloud shares`, run as often as wanted. It imports
what connects accounts that are there and names the accounts the rest waits
for.

**Each item is imported once.** `inplace.nc_import_shared` remembers it. A
later run does not bring back what a user has revoked or changed in Enoiko.
The memory goes with the account, so an account imported again with
`--replace` gets its shares again.

**Groups** become Enoiko groups with their members. An id Enoiko does not
allow as a group name is rewritten (`Büro 2. OG` → `Buero-2.-OG`), the
original stays as description. An existing group of that name is never
reused: its members would get what was not meant for them. Nextcloud's
`admin` group is a role in Enoiko and only comes over when something is
shared with it.

**The administrator's settings for sharing come first**, with the first
account and once (`nc_instance.settings_taken`, step 117): otherwise people
could share under looser rules until the last step. Only those Enoiko acts on
([app config](nc-app-config.md)) are taken. Nextcloud 35.0.4 stores some
switches as `1` and others as `yes` (measured); Enoiko gets `yes` for both.
Where a list names a group that is called differently in Enoiko, the list
follows when the group is made, and `admin` becomes a group when a list names
it. Until the groups are there, a rule that allows sharing only to or within
groups lets nobody share.

**Shares** become grants with the role the
[share API](nc-share-api.md) gives the same permission bits, made by whoever
made them there, with their expiry date. Recipients are not notified.

**Every share keeps its number**, by which clients and scripts name it
(`inplace.nc_share_ids`). Numbers Enoiko gives itself start a million above
Nextcloud's highest, from the first account on. Where two of Nextcloud's
shares became one grant, the first one's number counts.

**Public links keep their address**: the token, password (Argon2 hash),
expiry date, label, note and download limit with its count, and what
visitors may do, up to only uploading
([links that take uploads](nc-resharing-and-link-uploads.md)). Such a link
never has a grant on the folder, not even while it is imported. The right to
share on comes over with a share, too.
`/index.php/s/<token>` and `…/download` lead to the link's page.

**Shares with other servers go on without them noticing**
([federation](nc-federation.md)). The other server mounts a share with its
token and names it by Nextcloud's number, so both are kept
(`nc_federated_shares.provider_id`, step 114;
`nc_federated_reshares.sender_id`, step 115). What other servers shared with
an account comes over with the account, needing nobody else here; one not yet
accepted keeps its notification. Nextcloud does not store where the other
server takes notifications, so that is looked up when there is one.
Shares passed on to a third server come over on both sides: with the owner
(somebody elsewhere asked for the share) and with whoever passed on what they
received. Nextcloud keeps the partner's number for each in
`federated_reshares`, and `mounts` tells which received share it was made of
(measured with two servers that mount each other's shares). The
server's signing key is made anew: the reference takes a changed key at the
known address (measured).

**Favourites on files of others** come with the shares, if the account can
still see the file: Nextcloud keeps the mark when a share ends. Those in a share
from another server come with that share (`nc_remote_favorites`).

**Never more than before.** Left out, and counted in the report:

* links that forbid downloading: Enoiko's page for links would offer it.
  Between people such a share comes over and stays for looking only;
* expired and declined shares, and links whose password hash is too old;
* team and chat shares, shares with groups on other
  servers: no counterpart.

The same item shared twice with one recipient on different terms is one
grant in Enoiko. The first share counts, unless the other gives more in every
respect.

# Consequences

* A share allows what it allowed, to the bit
  ([nc-share-rights](nc-share-rights.md)).
* Where a recipient had the item in their own tree, or that they had removed it
  from there, is kept (`inplace.nc_share_targets`) for the day shared items appear in the
  recipient's Nextcloud tree; until then they are under "Shared" in the web UI,
  and a recipient's desktop client removes its local copy of them.
* A running server notices new group members after up to 30 seconds.

# Rejected alternatives

* **Shares during the account import** — the other end is often not there yet,
  and nobody could try an account before others see its files.
* **Keeping shares in step on every run** — it would undo what users changed.
