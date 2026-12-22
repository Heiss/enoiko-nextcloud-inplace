---
type: Decision
title: Photo albums are lists of files in the layer's own tables
description: /remote.php/dav/photos/<uid>/albums over inplace.nc_albums and nc_album_files, measured against the reference; what an album shows is authorized on every read.
tags: [photos, compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-22T08:30:00Z" }
---

# Context

Nextcloud's Photos app and the mobile apps keep albums under
`/remote.php/dav/photos/<uid>/albums/`. Upstream Enoiko has no albums, so
every request there got a 404.

# Decision

An album is a row in `inplace.nc_albums`, its contents are rows in
`inplace.nc_album_files` (layer schema step 201) that point to files. The
files stay where they are: a photo taken out of an album or an album
deleted leaves them alone, and a purged file leaves its albums.

What an album shows is decided on every read. Its files go through
upstream's authorization engine for the caller, so a photo from a share
that has ended is gone from the album.

A photo's content comes from the files handler, with ranges and
conditional requests.

`inplace/tests/nc-compat/test_photo_albums.py` pins the answers and passes
against the 35.0.4 reference and against Enoiko.

# Different from Nextcloud on purpose

* `MOVE` of a file into an album is refused. Nextcloud carries it out as
  a copy into the album followed by the deletion of the file: the file is
  in the trash and the album is empty.
* `sharedalbums/` is listed under its own address. The reference lists it
  as a second `albums/`.
* An unknown property in a `PROPPATCH` is refused (403) and not confirmed
  and dropped.
* External accounts cannot create albums.

# Not yet

* **Shared albums** (`nc:collaborators`, `sharedalbums/`). A list of
  collaborators that is not empty is refused.
* **Places**. The collection is empty. Nextcloud derives place names from
  a GeoNames file it downloads.
* **`PUT` into an album.** Nextcloud stores the file in the account's
  upload folder and adds it.

# Import

`enoiko nextcloud import` brings an account's albums with their place, dates
and its own photos, in the order they were added
(`src/inplace/import/albums.rs`). Photos of other accounts are in an album
only when it is shared and someone else added them: Nextcloud refuses to add
a file that is merely shared with the owner. They come with `enoiko nextcloud
shares`, and the album shows them if its owner may read them.

Until Enoiko can share albums, the people an album is shared with do not see
it; the report counts such albums. An album that fills itself by a filter
arrives with the photos it has. Pinned by `inplace/tests/nc-import`.
