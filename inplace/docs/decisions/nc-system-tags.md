---
type: Decision
title: System tags live in the layer's own tables, measured against the reference
description: /remote.php/dav/systemtags and systemtags-relations over inplace.nc_systemtags and nc_systemtag_objects; assignments cascade with their file or folder.
tags: [files, tags, compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-22T02:30:00Z" }
---

# Context

Nextcloud's system tags are global labels that any account can attach to
the files it can write. The web UI, the mobile apps and the files search
use them over DAV (`/remote.php/dav/systemtags/`,
`/remote.php/dav/systemtags-relations/files/<fileid>/<tagid>`). Upstream
Enoiko has no tags, so every one of these requests got a 404.

# Decision

The layer keeps tags in `inplace.nc_systemtags` and assignments in
`inplace.nc_systemtag_objects` (layer schema step 9). An assignment names
a file or a folder through a foreign key with `ON DELETE CASCADE`, so a
purged file leaves no assignment behind and nothing needs to sweep them.
`storage.nextcloud_object_ids` only translates the numeric id in the URL.
Its rows are never deleted, so it cannot carry the cascade.

The rules were measured on the 35.0.4 reference and are pinned by
`inplace/tests/nc-compat/test_systemtags.py`. That test passes against
both sides.

* Any account may create a visible, assignable tag. Only an admin may
  create any other kind, and a refusal is 400 "Not sufficient
  permissions". Names are trimmed and unique without regard to case
  (409).
* Only an admin renames, recolours or deletes a tag (403). A tag that the
  caller cannot see is absent (404, or 412 on assign), so names do not
  leak.
* Reading assignments needs read access to the file. Changing them needs
  update access and an assignable tag. A second assign is 409, and
  removing a tag that is not assigned is 404.
* A tag's ETag moves whenever its assignments change (`revision`).

Externals (Nextcloud's guests) may use the tags they see, but they may not
create one. Under deny-by-default they are not accounts of the instance.

The admin checks sit in the layer's tag service, not in a route
declaration. Whether a `POST` needs an admin depends on the body's flags,
which a route gate cannot read. Each refusal writes a `systemtag.denied`
audit line.

# Tags on the files tree

Measured on the reference:

* `nc:system-tags` in a files `PROPFIND` or `REPORT` lists each node's
  tags as `<nc:system-tag oc:can-assign oc:id oc:user-assignable
  oc:user-visible nc:color>name</nc:system-tag>`, sorted by name. An
  untagged node answers `<nc:system-tags/>`.
* `REPORT oc:filter-files` with `oc:systemtag` rules answers the nodes that
  carry every named tag (AND). A rule naming a tag that does not exist, or
  one the caller cannot see, is `412 Cannot filter by non-existing tag`.

Upstream's files writer is left untouched. `src/inplace/dav/tag_props.rs`
adds the property to the streamed response one `<d:response>` at a time,
keyed by `oc:fileid`, with one query per page. It does this only when the
request names the property: upstream always writes its whole property set,
and the extra query costs a round trip per page. The filter hands
upstream's favorites REPORT the tagged nodes in place of the favorites, so
the response is written by the same code.

Deviations: the filter searches the caller's own tree. Nextcloud also
finds tagged nodes inside incoming shares.

# Tags for some groups

A tag that is visible but not assignable can name groups whose members may
assign it all the same (`groups` when it is made, `oc:groups` afterwards,
`|` between the names; layer schema step 219). Measured on the reference:

* The names need not be groups that exist, and they are kept while the tag is
  assignable or hidden, but only shown and used when it is restricted.
* Only an administrator may ask for `oc:groups`. Anybody else gets 403 for the
  whole request.

`inplace.nc_may_assign_tag` is the one place that says who may assign a tag:
tagging, `oc:can-assign`, and the rules people make for themselves ask it. The
importer brings the groups with the shares, when the groups are there, once
per tag.
