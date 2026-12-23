---
type: Log Entry
title: Public links that forbid downloading, as in Nextcloud
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-23T19:25:00Z" }
---

* **Feature**: a public link whose attributes forbid downloading, or that
  hides the download, behaves as on the reference: `/s/{token}/download`
  answers 403 `"Share has no download permission"` or 404,
  `public.php/dav` still shows the content, and its PROPFIND carries
  `nc:share-attributes` and `nc:hide-download`. Enoiko's page of the link
  shows no download button (`download` in `/api/public-link/{token}`,
  seams in `FileViewer.svelte` and `PhotoLightbox.svelte`). Asked for by
  the importer, which left such links out because Enoiko's page offered
  the download anyway. Pinned in `test_link_download.py` and
  `PhotoLightbox.test.ts`.
