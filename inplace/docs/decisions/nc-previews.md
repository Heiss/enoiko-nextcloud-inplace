---
type: Decision
title: Previews in Nextcloud's sizes, for every address a client asks at
description: One size rule and one renderer for previews by id, by path, of versions, of the trash and of links; made on demand and kept, without the previewgenerator app.
tags: [compatibility, previews, performance]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T02:20:00Z" }
---

# Context

A client asks for `x` by `y` pixels, whole (`a=1`) or cut to fill (`a=0`),
and lays out its grid by what comes back. Upstream answered three fixed
sizes of WebP at one address. Measured on the reference (35.0.4), pinned by
`inplace/tests/nc-compat/test_previews.py`:

* **Size**: the asked size is raised to the next of 64, 256, 1024 and 4096
  and never above the picture's own. Whole pictures keep their proportions;
  a cut one is scaled first, then cut in the middle.
* **Type**: PNG stays PNG and GIF becomes GIF, WebP stays WebP, everything
  else is JPEG.
* **Files with a picture inside**: OpenDocument files and Krita drawings
  show the preview their program saved in them.
* **Refusals**: an unknown id 404, a size of 0 a 400, and with
  `mimeFallback=true` a 303 to the picture of the file type.
* **Addresses**: `core/preview`, `core/preview.png` by path,
  `apps/files/api/v1/thumbnail/…`, `apps/files_versions/preview`,
  `apps/files_trashbin/preview`, `apps/files_sharing/publicpreview/<token>`
  and `/s/<token>/preview`, each with and without `/index.php`.

# Decision

* **`src/inplace/previews/`** has the size rule (`size.rs`), the renderer
  (`render.rs`) and the addresses (`routes.rs`). Albums, links, versions and
  the trash all go through it.
* **No previewgenerator.** That app exists because Nextcloud makes previews
  when they are first looked at, which is slow. Upstream already makes them at
  the upload. JPEG previews up to its largest size are cut from those; larger
  ones and the other types are made from the original once and kept as derived
  blobs, which go when the content goes. There is no command to run by cron.
* **Bounded**: two pictures at a time are drawn, none above 50 megapixels,
  and a picture, or a file with a picture inside, is opened up to 128 MB.
* The pictures of file types are Enoiko's own icons at Nextcloud's
  addresses, not copies of Nextcloud's.

# Differences that stay

* `Cache-Control` is `private, no-cache` with an `ETag`, where Nextcloud lets
  a preview be used for a day. A changed right counts at once; the client
  asks again and gets a 304.
* A link with a password answers 404 until it is unlocked (Nextcloud 401), and
  a link that only takes uploads 404 (Nextcloud 403).
* Videos have a preview where the server has a still
  ([photo facts](nc-photo-facts.md)).
* The `Location` of the 303 is a path, not a whole address.

# Rejected

* **Every size at the upload**, as previewgenerator can: storage for sizes
  nobody asks for.
