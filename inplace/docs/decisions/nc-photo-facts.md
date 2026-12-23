---
type: Decision
title: Photo sizes are measured, videos get stills and dates, live photos stay together
description: What Nextcloud tells its photo clients about pictures and videos, as measured, and how a video gets a preview without ffmpeg in the image.
tags: [compatibility, photos, container]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T01:32:00Z" }
---

# Context

The mobile apps and the Photos app lay out their grid with
`nc:metadata-photos-size`, sort by `-original_date_time` and draw a tile when
`nc:has-preview` says so. Measured on the reference (35.0.4, PHP 8.5, no
ffmpeg), pinned by `inplace/tests/nc-compat/test_photo_facts.py`:

* **Size**: of JPEG, PNG and WebP, measured from the picture. EXIF only turns
  it: with orientation 5 to 8 width and height change places, if the EXIF data
  also have a part about the shot. The size EXIF claims does not count. GIF,
  BMP, TIFF, SVG and broken files have none.
* **Date**: of JPEG, PNG, WebP, HEIC, MP4 and MOV. A picture's own, else the
  modification time. For a video always the modification time, whatever its
  container says. Other types, WebM and MKV among them, have none.
* **Videos** go into albums like photos. Without ffmpeg `nc:has-preview` is
  `false` and the preview answers 404.
* **Live photos**: the iOS app uploads a picture and a video and writes the
  other's file id into `nc:metadata-files-live-photo` of each. The video is
  then `nc:hidden`. Moving, renaming, copying, deleting and restoring one does
  the same to the other. Deleting the video alone is a 403, a new extension or
  a taken name for the other half a 500 (MOVE) or 403 (COPY).

Upstream took the size from EXIF only, so most pictures had none and edited
ones a wrong one. It gave videos without a date the year 1904 (zero in an
MP4), at the far end of the timeline. And since it stopped creating the folder
`.thumbnails`, no new installation got a still of any video, with ffmpeg or
without.

# Decision

* **Measured once per content** (layer schema step 205, `nc_photo_sizes`). A
  trigger on `storage.files` notes new content, `src/inplace/photos/facts.rs`
  reads its first 64 KB, and up to 16 MB where that is not enough. Existing
  photos are measured after the update. Upstream's own metadata stay as
  they are.
* **1904 is no date**: a trigger on `storage.content_metadata` drops it, and
  the step clears what is there.
* **Stills of videos are upstream's**, now also for Nextcloud's clients
  (`src/inplace/video_preview.rs`): made by ffmpeg when the server has one, or
  sent by the browser that uploaded the video. `nc:has-preview` is `true` for
  the videos that have one.
* **The image stays without ffmpeg.** Nextcloud's own image has none either.
  Whoever wants stills adds a static one:

  ```dockerfile
  FROM enoiko-nc-dropin
  COPY --from=mwader/static-ffmpeg:8.0.1 /ffmpeg /ffprobe /usr/bin/
  ENV OXICLOUD_FFMPEG_PATH=/usr/bin/ffmpeg
  ```

* **Live photos are handled before upstream's dispatch**
  (`src/inplace/dav/live_photos.rs`): the request for the other half is a
  request of its own, with every check. Only files that name each other and
  are in the same folder count as one.

# Differences that stay

* The size is there a moment after the upload instead of with it.
* The size of a HEIC photo is what its EXIF data say, until
  [HEIC](heic-and-avif.md) is decided. No real HEIC file was measured on the
  reference.
* Live photos are linked for Nextcloud's clients only. Enoiko's web client
  shows and moves the two files separately. A copied folder has its live
  photos unlinked, and a live photo moved within a share mounted into the tree
  leaves its video behind.
* A video uploaded before ffmpeg was added keeps no still.

# Rejected

* **Decoding video in the server**: it would take a decoder for every common
  codec in the binary, for what a static ffmpeg next to it does.
* **ffmpeg in the image**: many megabytes of decoders for untrusted files,
  for a feature that Nextcloud's own image does not have.
* **Correcting upstream's width and height**: its own pages and jobs use
  them, and it writes them again.
