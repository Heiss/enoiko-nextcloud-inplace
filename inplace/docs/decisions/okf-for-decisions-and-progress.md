---
type: Decision
title: Decisions and progress are written in OKF v0.3
description: Conventions of this bundle - concept types, lifecycle, who verifies, and where things that are not decisions go.
tags: [docs, okf]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-20T14:00:00Z" }
sources:
  - id: okf-spec
    resource: https://github.com/open-knowledge-format/open-knowledge-format/blob/main/SPEC.md
    title: Open Knowledge Format v0.3
---

# Decision

The layer's decisions and progress are an OKF v0.3 bundle rooted at
`inplace/docs/`.[^okf-spec] Upstream's own docs (`docs/architecture/`,
`docs/plan/`) stay as they are: they describe Enoiko, this bundle
describes the layer.

# Conventions

| `type` | Used for | Location |
|---|---|---|
| `Decision` | One choice, its reasons, rejected alternatives | `decisions/` |
| `Roadmap` | Ordered work items and their state | `progress/roadmap.md` |
| `Compatibility Report` | Measured result of the compatibility suite | `progress/` |
| `Seam Registry` | Upstream files the layer changes | `progress/seams.md` |
| `Playbook` | A procedure to follow | `playbooks/` |

* **Lifecycle.** A decision is written with `status: draft` in the pull
  request that proposes it. When a person approves it, they set
  `status: stable` and add `verified: { by: "human:<github-login>", at: ... }`
  — that is what makes it *human-reviewed* (OKF §5.3). An agent that later
  rewrites it moves `generated.at` forward, which drops it back to
  unverified until a person confirms again. A replaced decision is kept
  with `status: deprecated` and `superseded_by`.
* **Actors.** Agents write `generated.by` as `<tool>/<model>`, people as
  `human:<github-login>`.
* **History** goes in `log.md` (newest date first), one line per change of
  substance; git keeps the rest.
* **Freshness.** `stale_after` only where a real review date exists (the
  compatibility baseline goes stale with the next upstream sync).
* **Not here:** how to run a test belongs next to the test (a README is
  fine, it is not a concept); a fact about Enoiko itself belongs upstream.

[^okf-spec]: Open Knowledge Format v0.3
