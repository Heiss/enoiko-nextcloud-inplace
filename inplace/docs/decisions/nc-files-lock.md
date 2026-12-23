---
type: Decision
title: File locks like Nextcloud's files_lock
description: User locks over WebDAV (X-User-Lock) and OCS, nc:lock properties, and who may write a locked file.
tags: [files, locking, compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-22T14:50:00Z" }
---

# Context

The desktop client's "Lock file" action and the Office integrations lock a
file so that nobody else changes it while it is open, and show a file that
someone else locked as read-only. Enoiko had WebDAV locks (RFC 4918) but
not Nextcloud's user locks, so the header was ignored and a lock stopped
nobody.

Measured on the reference (35.0.4, files_lock 35.0.1):

* `LOCK` with `X-User-Lock: 1` is 200 with a `d:prop` answer: `d:getetag`
  and `nc:lock` 1, `nc:lock-owner-type` 0, `nc:lock-owner`,
  `nc:lock-owner-displayname`, `nc:lock-owner-editor` (empty),
  `nc:lock-time` (epoch), `nc:lock-timeout` 0, `nc:lock-token`
  (`files_lock/<uuid>`). Locking again as the owner is 200.
* `UNLOCK` with the header answers the same properties emptied; on a file
  that is not locked it is 412.
* Someone else's `PUT`, `DELETE`, `MOVE`, `LOCK` or `UNLOCK` is 423 with
  Sabre's `Locked` error and `d:lock-token-submitted`. The owner writes as
  usual.
* Someone who may only read the file cannot lock it (500 with an exception,
  over WebDAV and OCS).
* PROPFIND gives `nc:lock` (`1` or empty) and the other properties.
* `PUT` / `DELETE /ocs/v2.php/apps/files_lock/lock/{fileId}` lock and
  unlock over OCS.
* Capability: `files.locking = "1.0"`, `files.api-feature-lock-type`.

# Decision

* A lock is a row of `inplace.nc_file_locks` (layer schema step 15), one
  per file, gone with the file or the person. No timeout, as the
  reference's default.
* The check runs where the native lock check already runs on the
  Nextcloud surface (`inplace::files::lock_refusal`, now in two halves so
  no request is held across an `.await`): PUT, PATCH, DELETE, MOVE (both
  ends), COPY (destination) and user LOCK/UNLOCK by anyone but the owner
  are 423 with an `audit` line `files_lock.write_refused`.
* Whether any lock exists is cached for 30 seconds, so an instance without
  locks pays nothing per write. A lock taken on this instance counts at
  once.
* The properties are added to a PROPFIND answer that asks for them, by
  `oc:fileid`, replacing the empty `nc:lock` upstream writes.
* OCS lock and unlock check `Update` on the file through the
  authorization engine; a file the caller may not change is 404. A user
  `LOCK` checks the same and answers 403.

# Consequences

Writes through the REST API and the web UI do not check user locks yet;
the Nextcloud clients and Office integrations, which set and honour them,
go through the Nextcloud surface. Lock types other than a user lock
(app and token locks of Text or Office) are not implemented.
Pinned by `test_file_locks.py` on both targets.
