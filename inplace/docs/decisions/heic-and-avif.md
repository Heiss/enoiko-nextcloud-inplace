---
type: Decision
title: HEIC and AVIF are decoded by heifer, once it is measured
description: Which decoder could give iPhone photos previews, faces and tags, what is checked about it and what is not.
tags: [photos]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-22T18:15:00Z" }
---

# Context

iPhones store photos as HEIC. Enoiko reads their capture date and position,
but has no decoder for the picture: no preview, no faces, no tags, no search.
AVIF is the same. Upstream looked for a decoder on 2026-10-07 and found none
that fits (`docs/plan/Photos-People-Places.md` § 0.6). A decoder must

1. have a licence that fits MIT,
2. need no C toolchain, because the binary is static and runs
   [on an empty image](scratch-runtime-image.md),
3. decode HEVC, not only AV1,
4. handle HDR, which iPhones shoot,
5. run on a small CPU without AVX in little memory.

# Candidates, 2026-12-22

| crate | licence | HEIC | AVIF | why (not) |
|---|---|---|---|---|
| **`heifer` 1.9.0** | MIT or Apache-2.0 | yes | yes | see below |
| `heic-decoder` 0.1.1 | MIT or Apache-2.0 | yes | no | no colour management or tone mapping |
| `oxideav-heif` 0.0.16 | MIT | yes | yes | a framework of some 400,000 lines, at 0.0.x |
| `rav1d` 1.1.0 | BSD-2-Clause | no | AV1 only | needs a container parser, and does not help HEIC |
| `heic`, `zenavif`, `rav1d-safe` | AGPL-3.0 or commercial | yes | yes | licence |
| `libheif-rs` | binds an LGPL C library | yes | yes | C toolchain |

# Proposal

`heifer`, pinned to an exact version, with the features `heic` and `avif` and
without its encoders.

Checked in its source: the licence, no `unsafe`, no build script, and three
crates of its own as its only dependencies. It has limits for pixels, memory
and threads, and a preview mode that decodes tile by tile.

Claimed by the project and **not checked here**: output identical to ffmpeg
and dav1d on the conformance files, tone mapping of HDR photos, and its speed,
which it gives for Apple silicon only.

Against it: the first release is from 2026-10-08 with 64 releases since,
from one project. It would stand behind one function, so another decoder can
take its place.

# Before it goes in

* Time and memory on real photos, one thread, without AVX.
* The same picture as another decoder makes of the file.
* Damaged and hostile files: an error, never a crash or a hang.

# How it would go in

`decode_bounded` (`src/infrastructure/services/image_decode.rs`) recognizes the
two formats by their first bytes, and the list in
`ThumbnailService::is_supported_image` gets their types. Previews, faces, tags
and search all decode through that function. Photos the catalogue has refused
are queued once more.
