---
type: Log Entry
title: Photo sizes, videos and live photos
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T01:32:00Z" }
---

* **Decision** (draft): [photo sizes, videos, live photos](../decisions/nc-photo-facts.md). `nc:metadata-photos-size` is measured from the picture (layer step 205), videos have their date and, where there is a still, a preview; those without a date are no longer from 1904. The two files of a live photo move, copy, go and come back together. Fixed on the way: upstream made no stills of videos in a new installation. `test_photo_facts.py` passes on both targets.
