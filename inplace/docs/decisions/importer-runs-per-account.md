---
type: Decision
title: Accounts are imported one at a time, whole or not at all
description: How enoiko nextcloud import works - per account, switched on only when complete, restartable, with Nextcloud's file ids and instance id kept.
tags: [importer, migration, identity]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-22T00:20:00Z" }
---

# Context

The person wants to bring over one account, try it out, and then bring the
others one by one; shares and other settings come as a separate last step.
Clients keep running with the credentials and the sync state they have.
[Where the importer lives](importer-is-an-enoiko-subcommand.md) is decided
already.

# Decision

**Commands.** `enoiko nextcloud check`, `import --user <uid>` (repeatable)
or `--all`, `status`. Exit code 0 done, 1 something failed, 2 refused
before starting. The [playbook](../playbooks/import-from-nextcloud.md) shows
the order.

**Nextcloud is only read.** Its database sessions are set read-only, and its
files are copied, never moved. Going back is always possible.

**An account is switched on only when everything arrived.** It is created
inactive. A file that cannot be read, or an object Enoiko does not accept,
is a *problem*: it is named, and the account stays off. Running the same
command again removes the partial account and starts over. A finished
account is only imported again with `--replace`, which deletes it first. An
account the importer did not create is never touched.

**A second run brings what changed.** There is no separate delta mode: `--all
--replace` imports every finished account again and reads only new and changed
content. It leaves out accounts that were used in Enoiko since their import (a
sign-in or an app password), because those may hold what Nextcloud does not;
`--user` names them on purpose. What other accounts brought along about a
replaced one (shares, activities, reminders, names of shared calendars) is
forgotten with it, and `shares` brings it again.

**Content is read once.** `inplace.nc_import_content` remembers which blob a
Nextcloud file id, ETag and size became, so a repeated import only writes
metadata. That holds after a crash or a power cut, too.

**Large accounts.** Eight files are read at a time, because small ones mostly
wait for the databases. The importer's own database sessions have no
statement timeout, which is meant for requests and stopped the removal of a
large account; and they do not wait for the disk after every commit
(`synchronous_commit = off`), only at the end of an account and of the shares.
If the database server crashes in between, the account is unfinished and is
imported again.

**What clients recognise stays the same:** the uid's spelling, file ids
(`storage.nextcloud_object_ids`; new ids start 10⁹ above Nextcloud's
highest), the instance id (the import is refused unless
`OXICLOUD_NEXTCLOUD_INSTANCE_ID` equals Nextcloud's), modification dates,
trash names and deletion dates, login password, and
[app passwords](nc-app-passwords-keep-working.md).

**Identity.** Argon2 password hashes are taken over as they are. A user_oidc
account is linked by the issuer and subject of its latest session; without
one it is matched by email at the first SSO sign-in, except for
administrators, who must be linked by hand. Imported email addresses are
never marked as verified. An account without a usable address gets
`<uid>@no-email.invalid`.

**Old file versions come along**, with their dates and labels, through the
same `insert_version` the server uses
([versions](nc-file-versions.md)); a trashed file keeps its own. A version
that cannot be read is a problem like a missing file.

**Credentials come along**: app passwords
([decision](nc-app-passwords-keep-working.md)), the TOTP second factor with
its backup codes ([decision](nc-totp.md)) and what users granted to OAuth2
clients ([decision](nc-oauth2.md)).

**What has no place in Enoiko yet is counted, not dropped silently:** shares
and similar appear as notes in the report. They do not keep the
account off.

# Consequences

* Accounts can be on either server during the move; which server a user's
  clients reach is outside the importer.
* Enoiko names a calendar object `<UID>.ics`. Where Nextcloud used another
  name, clients fetch that object again once.
* Desktop clients download no unchanged file again: file
  [ETags are kept](nc-etags-kept.md).
* File dates follow Nextcloud's own lower bound
  ([X-OC-Mtime](nc-client-mtime.md)).
* CI runs the suite against MariaDB. PostgreSQL and SQLite sources were run by
  hand (`NC_IMPORT_DB=pgsql|sqlite`), as was S3 (`NC_IMPORT_STORAGE=s3`); repeat that when a query changes.
* Files are read from the data directory or from an S3 bucket used as primary
  storage, also with several stores or one bucket per account.
* Tags come with the account's files. The tags themselves belong to the
  instance: the first account brings them all. Where Nextcloud holds one name
  for tags of different kinds (hidden, restricted), the later one gets a
  number, because one tag would show or allow more than either did.
* Refused for now, with a message: other object storages, buckets encrypted
  with a client's key (`sse_c_key`), server-side encryption, and uids Enoiko
  does not allow as user names.
* Tested by `inplace/tests/nc-import/`: a real Nextcloud 35.0.4
  is filled over its own APIs, and each imported account must answer clients
  as it did there. `run.sh rehearsal` goes through the whole move with a
  Nextcloud in use and a real desktop client that is switched over.
  `run.sh bulk` imports a generated account of any size and kills the importer
  on the way.
* An import killed on the way can leave the references of the few contents it
  had in hand counted one too high: they would be kept after their last file
  is deleted. Upstream's job `manifests_consistency` finds that, and corrects
  it when run with `repair`.

# Rejected alternatives

* **Everything in one run** — one bad account would hold up all others, and
  nobody could try the result first.
* **Updating a finished account from Nextcloud** — changes made on both sides
  would need merging; starting over is simple and cannot mix states.
* **Switching on an incomplete account with a warning** — desktop clients
  would take missing files for deletions and delete the local copies.
