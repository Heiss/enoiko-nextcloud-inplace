---
type: Decision
title: File versions are kept by a trigger and counted as blob references
description: An overwrite turns the old content into a row of inplace.nc_file_versions in the same transaction, and the reference registry counts those rows, so the garbage collector never reaps version content.
tags: [files, versions, storage, compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-22T00:40:00Z" }
---

# Context

Nextcloud keeps old versions of every file (`files_versions`). The
desktop, web and mobile clients list, download and restore them under
`/remote.php/dav/versions/<uid>/versions/<fileid>/`. Upstream Enoiko keeps
no history. An overwrite (`swap_blob_hash`) releases the old content's
reference, and the garbage collector deletes the content after its grace
period (`files.versions`).

Upstream's blob store counts references. Any table holding a blob hash
must take a reference **and** be known to the
[reference registry](../../../src/application/ports/blob_reference_ports.rs).
If it is not known, `blobs_consistency` / `manifests_consistency` repair the
count down to what they see. The collector then deletes content that is
still in use. Upstream's own plan (`docs/plan/derived-blobs.md`, "Versioning")
names a versions table as one more reference source.

# Decision

* **Where versions come from.** Layer schema step 7 adds
  `inplace.nc_file_versions` and an `AFTER UPDATE OF blob_hash` trigger on
  `storage.files`. When the hash changes, the trigger:
  1. takes a reference on the old blob through upstream's
     `storage.add_blob_references`;
  2. writes the version row;
  3. runs the expiry.

  All three happen in the overwrite's own transaction. So there is no
  moment at which the old content has lost its last reference. Upstream's
  Rust code is not touched. `swap_blob_hash` is upstream's only statement
  that changes a file's hash. The all-zeros placeholder hash of a
  write-behind file is not a version.
* **Releasing.** Deleting a version row releases its reference through
  upstream's `storage.decrement_blob_ref` trigger, the same pair that
  `storage.file_attached_blobs` uses. Rows go with their file
  (`ON DELETE CASCADE`), including when the trash is emptied.
* **Counting.** `inplace::dav::versions::reference_registry` is upstream's
  `built_in_registry` plus a versions source, counted at both levels like
  `storage.files`. It is handed to the blob handler where DI builds it
  (seam in `common/di.rs`). The collector and the consistency jobs read
  the registry from the blob handler, so all three agree.
  Upstream's golden SQL tests keep testing upstream's registry unchanged.
* **Name and expiry.** A version is named by its content mtime in seconds,
  as in Nextcloud. Expiry follows Nextcloud's automatic rule: one version
  per 2 s, 10 s, minute, hour, day and week, by age. It runs for a file
  whenever that file gets a new version. Expiry keeps the newest version
  and every labelled one. A version that would share a second with a kept
  one moves to the next free second; Nextcloud overwrites the older one
  instead.
* **DAV.** `src/inplace/dav/versions.rs` supports:
  * `PROPFIND`, `GET` and `HEAD`, which need read access to the file;
  * `MOVE` to `restore/target`, `PROPPATCH nc:version-label` and `DELETE`,
    which need update access.

  A restore goes through upstream's `update_file_content_by_id_with_perms`.
  That checks access and quota and fires the lifecycle hooks, and the
  current content becomes a version, as in Nextcloud. The restored file
  gets the version's mtime, as Nextcloud does.
* **Import.** `insert_version` records a version that did not come from an
  overwrite (the Nextcloud importer) and takes its reference in the same
  transaction.

Alternatives considered:

* Keep versions as hidden `storage.files` rows. Rejected: they would leak
  into listings, search, quota and sync.
* Store them in `storage.file_attached_blobs`. Rejected: its `kind` is
  constrained, and attachments are copied with their file, which versions
  must not be.
* Register the source in upstream's `built_in_registry`. Rejected: that
  edits upstream's golden SQL tests, which every upstream change to the
  registry would then conflict with.

# Consequences

* Version content counts against no quota. Nextcloud limits it to half of
  the free space. Not done yet.
* Expiry only runs when the file is written again. A file left alone keeps
  its versions until its next write. Nextcloud thins them in a background
  job.
* Collaborative editing writes a version on every flush. The expiry thins
  them to Nextcloud's density.
* `files.versions` matches. Pinned by `test_versions.py`, which also
  recomputes every manifest's reference count including versions and
  expects no drift.
