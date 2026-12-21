---
type: Seam Registry
title: Seam registry
description: Every upstream file this layer changes, why, and how a merge conflict there is resolved. Checked by just inplace seams.
tags: [upstream, layout]
status: stable
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-20T14:00:00Z" }
---

`inplace/tools/upstream.sh seams` diffs the branch against its merge base
with upstream and fails on any changed file outside `inplace/` that is not
listed below. The [overlay decision](../decisions/overlay-on-upstream.md)
explains why seams are kept this small.

| File | Change | On conflict |
|---|---|---|
| `README.md` | two-line fork notice above the logo, linking `inplace/` | keep upstream's side, re-add the notice at the top |
| `justfile` | `mod? inplace` after the `default` recipe | keep upstream's side, re-add the one line |
| `CLAUDE.md` | `@inplace/AGENTS.md` include for agents | keep upstream's side, re-add the one line |
| `.github/workflows/inplace-nc-compat.yml` | new file, the layer's CI | never conflicts (upstream does not have it) |
| `.github/workflows/inplace-image.yml` | new file, builds and boots the `enoiko-nc-dropin` image | never conflicts (upstream does not have it) |
