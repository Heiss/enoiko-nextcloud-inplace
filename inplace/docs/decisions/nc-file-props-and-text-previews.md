---
type: Decision
title: Nextcloud file properties and text previews come from the layer
description: The file props upstream leaves out are answered with Nextcloud's values for plain own storage; text and Markdown previews are rendered with a bitmap font.
tags: [webdav, previews, compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-21T02:40:00Z" }
sources:
  - id: props
    resource: ../../../src/inplace/props.rs
    title: Extra file properties
  - id: preview
    resource: ../../../src/inplace/text_preview.rs
    title: Text previews
---

# Context

Nextcloud's desktop and Android clients request `nc:is-mount-root`,
`nc:lock`, `oc:data-fingerprint`, `oc:downloadURL`, `nc:hidden`,
`nc:sharees`, `nc:rich-workspace`, `oc:comments-unread` and
`nc:has-preview` on every listing. Upstream's Nextcloud PROPFIND writer
left the first eight out, reported `has-preview` only for images, and sent
`OC-ETag` on writes but not on GET.

# Decision

* **Constant values, from the reference.** Enoiko has no mounts, locks
  (`files_lock`), backup restores, direct-download backends, comments or
  rich workspaces on this surface, so each prop gets the value Nextcloud
  35.0.4 gives an item without them (`false`, empty or `0`). Written by
  two calls from upstream's writers, so PROPFIND and REPORT agree. When one
  of these features arrives, its prop moves out of the constant list.
* **Text and Markdown previews are rendered by the layer**, because
  Nextcloud's default `TXT` and `MarkDown` providers make `has-preview`
  `true` for them, and claiming a preview that then 404s would be worse than
  the gap. The first 16 KiB are drawn in the 8×8 bitmap font of the
  `font8x8` crate (MIT, no font file, no rasteriser) and served as JPEG
  (since 2026-12-23 in [Nextcloud's sizes](nc-previews.md)).
  Rejected: a TrueType rasteriser plus an embedded font (more code and
  binary size for a tile seen at icon size).
* **`OC-ETag` mirrors `ETag`** on every Nextcloud-surface response that has
  one, as a response map at the router seam instead of a change per handler.

# Consequences

* `Cargo.toml` gains one dependency, a seam; a sync conflict there or in
  `Cargo.lock` is resolved by taking upstream's side and re-running
  `cargo add font8x8@0.3.1`.
* Remaining file-listing difference: `oc:owner-display-name` is the uid
  (display names, roadmap item 5).
