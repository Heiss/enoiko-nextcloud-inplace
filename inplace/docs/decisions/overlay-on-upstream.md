---
type: Decision
title: The layer sits on top of upstream Enoiko
description: New work lives under inplace/ or in new files; upstream files change only at registered seams.
tags: [upstream, layout]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-20T14:00:00Z" }
sources:
  - id: upstream
    resource: https://github.com/Enoiko/enoiko
    title: Enoiko upstream repository
---

# Context

This repository is a fork of Enoiko[^upstream]. Its purpose is narrow: make
Enoiko answer every request a Nextcloud client sends, so a Nextcloud server
can be replaced without touching a single client. Enoiko itself moves fast
(several commits a day), and every upstream improvement should reach this
fork with as little work as possible. A fork that edits upstream files
freely pays for each of those edits again at every merge.

# Decision

The fork is a **layer**: upstream files stay as upstream wrote them, and the
layer's work lives in places upstream never writes to.

| What | Where |
|---|---|
| Tests, tooling, docs of the layer | `inplace/` (this bundle is `inplace/docs/`) |
| CI of the layer | new workflow files `.github/workflows/inplace-*.yml` |
| Rust code (from the DAV-path work on) | new files under `src/inplace/`, one `mod inplace;` line as its seam |
| Recipes | `inplace/justfile`, loaded as the just module `inplace` |

Where the layer must change an upstream file (a route registration, a
`mod` line, a CLAUDE.md include) that change is a **seam**: as small as
possible, ideally one line, and listed in the [seam registry](../progress/seams.md)
with its reason. `just inplace seams` lists every upstream file the
branch changes and fails on one that is not registered.

# Consequences

* A merge conflict can only happen at a seam, and the registry says which
  ones exist, so a conflict is never a surprise.
* A behaviour change upstream would also want (a bug fix in a shared
  handler) is better proposed upstream than carried here; it then stops
  being a seam.
* Some changes cannot be a one-line seam (the uid case-folding fix touches
  the user model). They are registered like any other seam and are the
  first candidates to upstream.

# Rejected alternatives

* **Patch queue (quilt / stgit) re-applied on each upstream release** —
  every patch is re-resolved by hand when its context moves; rerere does
  this for merges without extra tooling.
* **Separate repository that vendors Enoiko as a submodule** — the layer
  needs to register routes inside the Rust crate, which a submodule cannot
  do without carrying patches anyway.

[^upstream]: Enoiko upstream repository
