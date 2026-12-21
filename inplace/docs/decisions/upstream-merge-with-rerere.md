---
type: Decision
title: Upstream is merged, never rebased, with rerere
description: How Enoiko upstream updates come in, and how resolved conflicts are reused across merges and clones.
tags: [upstream, git]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-20T14:00:00Z" }
sources:
  - id: git-rerere
    resource: https://git-scm.com/docs/git-rerere
    title: git-rerere documentation
---

# Decision

* Upstream `main` is brought in with `git merge --no-ff` on a branch
  `sync/upstream-<date>`, reviewed as a pull request like any other change.
  The fork's history is never rebased onto upstream.
* `rerere.enabled` and `rerere.autoupdate` are on in every clone that
  merges upstream (`just inplace upstream-setup`). A conflict at a seam that
  was resolved once is resolved the same way automatically the next time
  it reappears.[^git-rerere]
* rerere's cache (`.git/rr-cache`) is local and is not pushed. Instead
  `inplace/tools/upstream.sh train` replays every past merge commit and
  records its resolution, so a fresh clone learns all earlier resolutions
  from the history itself. The merge commits are the shared cache.

# Why merge, not rebase

* Upstream commit ids stay intact in our history, so `git merge-base`,
  `git log upstream/main..` and cherry-picks from upstream keep working.
* Rebasing would rewrite every layer commit at every sync, invalidate
  review history and pull-request links, and force-push a shared branch.
* rerere works for both; with merges its training data (the merge
  commits) is in the history permanently.

# Consequences

* Each sync is one merge commit whose diff is exactly "what upstream
  changed under our seams" (`merge.conflictStyle=zdiff3` shows the base).
* The [playbook](../playbooks/upstream-sync.md) is the procedure.

[^git-rerere]: git-rerere documentation
