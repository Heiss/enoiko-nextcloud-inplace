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

An album can be shared with accounts and groups (`nc:collaborators`,
`inplace.nc_album_collaborators`, step 202). They find it under
`sharedalbums/<name> (<owner's uid>)/`, see every photo in it, and add and
remove photos; name, location and collaborators stay the owner's.

* **A photo is shown on the authority of whoever added it**
  (`nc_album_files.added_by`, NULL for the owner). That account must be
  able to read the file, and to share it for anyone else to see it. The
  authorization engine is asked on each read, so losing the file or the
  right to it closes the photo for everyone in the album.
* Only a file one may share goes into an album. Nextcloud's rule is
  narrower and gives the same 403: the file must be one's own.
* A collaborator who leaves or is removed takes the photos they added
  along. Photos added by members of a group stay when the group is
  removed, and a member who leaves only takes their photos back: the share
  is the group's.
* The album opens a photo and its preview at
  `/apps/photos/api/v1/preview/<fileid>`; the file itself and
  `core/preview` stay closed. A favourite is set by whoever added it.

An album has at most one public link (collaborator type 3). The server
chooses its token. Whoever has it needs no account, reads
`/remote.php/dav/photospublic/<token>/` and
`/apps/photos/api/v1/publicPreview/<fileid>?token=…`, changes nothing, and
is not told whose album it is. `/apps/photos/public/<token>` is a plain
HTML page with the photos, without a script. No link is made, and none
works, when public links are off on the server.

**The policy of a drive holds inside albums.** Photos from a drive that
forbids sharing show only to whoever added them. A visitor with the link
also sees none from a drive that forbids public links, or that asks for a
password or an end date, neither of which an album's link has. The policy
is asked on each read, so a stricter one works at once.

Enoiko's photo page shows the same albums under "Albums", through
`/api/photos/albums` (`src/inplace/photos/albums_api.rs`): one service
decides for the page and for DAV. The page loads photos by way of the album,
because the files of other people are closed to the viewer anywhere else.
One difference to DAV: a rename never replaces an album that has the name
(409).

**Changing whom an album is shared with needs the `sharing` scope**, on the
page and over DAV, as creating any other share does. App passwords from the
login flow and imported ones
[have it](nc-app-password-sharing.md); one made by hand gets it when its
owner picks it. Without it the whole `PROPPATCH` is a 403 and changes
nothing. Nextcloud has no such scopes.

**`places/<town>/` lists photos by where they were taken.** The town is the
nearest one in GeoNames' `cities1000`, whose names Nextcloud uses too. The
table is part of the binary (1.8 MB, `inplace/tools/cities.py`, licence
[CC BY 4.0](https://creativecommons.org/licenses/by/4.0/), data from
[GeoNames](https://www.geonames.org)): nothing is downloaded, and no
position leaves the server. Towns are looked up when a client asks, from
the positions Enoiko already reads from photos, so nothing has to be
indexed. The photos are those of the caller's photo timeline. A place only
shows them: adding, removing and renaming are a 403. Pinned by
`test_photo_places.py`.

**`files/` tells what a photo says about itself** when a client asks:
`nc:metadata-photos-gps`, `-size`, `-original_date_time` and `-place`. The raw
EXIF (`-exif`, `-ifd0`) and `nc:metadata-blurhash` are not served.

A photo's content comes from the files handler, with ranges and
conditional requests.

**`PUT albums/<name>/<file>` uploads into an album.** The file goes to the
folder `Photos` of whoever uploads, created when missing, and into the
album. A taken name gets a number (`a (2).jpg`). Only the exact name the
album lists a photo under replaces that photo, and only for whoever added
it. `X-OC-Mtime` has no effect, as on the reference.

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
* The page of a public link that does not exist is a 404. Nextcloud answers
  200 and leaves it to its web app.
* A deleted photo leaves its place at once. The reference keeps listing it.
* Near the date line and the poles, `places/` finds the town that is really
  nearest. Nextcloud compares degrees.
* A favourite set through a place counts. The reference confirms it and drops
  it.
* External accounts cannot create albums.
* An unknown collaborator is a 400 and changes nothing. The reference
  answers 500, and changes nothing either.
* Replacing a photo someone else added is a 403, a 500 on the reference.

# Not yet

* **The size of a photo without EXIF.** Upstream reads width and height from
  the EXIF only, so `nc:metadata-photos-size` is missing for pictures that
  have none. Nextcloud measures the picture.
* **The DAV tree of the app `recognize`** (`/remote.php/dav/recognize/`). It is an
  app of its own and not measured. Faces are found by the
  [photo catalogue](photo-ml-in-rust.md).

# Import

`enoiko nextcloud import` brings an account's albums with their place, dates
and its own photos, in the order they were added
(`src/inplace/import/albums.rs`). Photos of other accounts are in an album
only when it is shared and someone else added them: Nextcloud refuses to add
a file that is merely shared with the owner. They come with `enoiko nextcloud
shares`, together with the accounts, groups and public links the album is
shared with; a link keeps its address. An album that fills itself by a
filter arrives with the photos it has. Pinned by `inplace/tests/nc-import`.
