---
type: Decision
title: Decisions and progress are written in OKF v0.3
description: Conventions of this bundle - concept types, lifecycle, who verifies, and where things that are not decisions go.
tags: [docs, okf]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-22T20:15:00Z" }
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
| `Log Entry` | One change of substance | `log/<date>-<slug>.md` |

* **Lifecycle.** A decision is written with `status: draft` in the pull
  request that proposes it. When a person approves it, they set
  `status: stable` and add `verified: { by: "human:<github-login>", at: ... }`
  — that is what makes it *human-reviewed* (OKF §5.3). An agent that later
  rewrites it moves `generated.at` forward, which drops it back to
  unverified until a person confirms again. A replaced decision is kept
  with `status: deprecated` and `superseded_by`.
* **Actors.** Agents write `generated.by` as `<tool>/<model>`, people as
  `human:<github-login>`.
* **History** is one file per entry, see [below](#history); git keeps the
  rest.
* **Lists** (`index.md`, the seam registry): put a new line next to the
  one it belongs with, not at the end, where every other branch adds too.
* **Freshness.** `stale_after` only where a real review date exists (the
  compatibility baseline goes stale with the next upstream sync).
* **Not here:** how to run a test belongs next to the test (a README is
  fine, it is not a concept); a fact about Enoiko itself belongs upstream.

# History

A change of substance gets a file `log/YYYY-MM-DD-<slug>.md` in the pull
request that makes it: `type: Log Entry`, a `title`, `generated`, and as
its body the entry in the form OKF §9 gives a log line (`* **Update**: …`),
with links relative to `log/`. `just inplace log` prints all entries as one
log, newest date first; `inplace/tools/log.py --check` (CI) checks their
form.

`log.md` holds the entries up to 2026-12-22 and gets no new ones. Every
branch added its line at the same place, the top, so nearly every merge
into `main` put the next pull request in conflict and cost it another CI
run; hardly any other file did. Files with different names cannot conflict.

* OKF makes `log.md` optional, and a file with a `type` is a concept, so
  the bundle stays conformant (§3.1, §11.1).
* `log/` has no `index.md`: a list of the entries would bring the conflict
  back, and OKF lets a reader make one (§8).
* Rejected: `merge=union` for `log.md` in `.gitattributes`. It helps only
  where git merges locally; GitHub still reports the conflict.
* Rejected: writing `log.md` from the entries and committing it. The
  written file would conflict like the old one.

[^okf-spec]: Open Knowledge Format v0.3
