---
type: Decision
title: The apps find a logo where the capabilities say
description: theming.logo names /core/img/logo/logo.svg, served with Enoiko's logo.
tags: [compatibility, clients, theming]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-23T05:20:00Z" }
---

# Context

The Android and iOS apps load `theming.logo` / `logoheader` from the
capabilities for the account header. Upstream names `<base>/logo.png`,
which Enoiko does not ship: a 404, no logo. The reference names
`<base>/core/img/logo/logo.svg?v=0` and serves it.

The other theming pages of the reference (`apps/theming/manifest`,
`icon`, `favicon`, `theme/*.css`) belong to Nextcloud's web interface,
which Enoiko replaces with its own; no official client loads them, so they
stay absent.

# Decision

* `logo` and `logoheader` name the reference's address
  (`src/inplace/theming.rs`, applied in `capabilities.rs`).
* That address answers Enoiko's own logo, not Nextcloud's artwork, through
  the `/core/img/{group}/{name}` route the file-type icons already use.
* `favicon` stays upstream's `/favicon.ico`, which the web build ships.
* Pinned by `test_client_capabilities.py::test_the_logo_the_apps_show_is_there`
  on both targets.
