---
type: Playbook
title: Merge an Enoiko upstream update
description: Fetch Enoiko upstream, merge it with rerere into a sync branch, check the seams, and open the PR.
tags: [upstream, git]
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-20T14:00:00Z" }
---

# Once per clone

```sh
just inplace upstream-setup   # remote 'upstream', rerere on, rr-cache trained from history
```

# Each sync

1. `just inplace upstream-sync` — creates `sync/upstream-<date>` from the
   current branch and merges `upstream/main` with `--no-ff`.
2. If it stops on conflicts: rerere has already applied every resolution it
   knows (and staged it). Resolve what is left — only registered
   [seams](../progress/seams.md) can conflict, and the registry says how —
   then `git add` and `git commit --no-edit`. rerere records the new
   resolution for the next sync.
   The generated API files (`openapi.json` and the TypeScript SDK) conflict
   almost every time; the script takes upstream's side, and
   `just gen-openapi` writes them anew. If upstream changed a type the layer
   uses, that run is also where it stops compiling.
3. `just inplace seams` must pass: a seam upstream made unnecessary is
   removed from the code and from the registry.
4. `just inplace nc-compat` — an upstream change may close or open a
   compatibility gap; update `known_gaps.toml` and the
   [baseline](../progress/compat-baseline.md) accordingly.
5. Push the branch, open a PR titled "Merge upstream Enoiko <short sha>",
   and add a [log entry](../decisions/okf-for-decisions-and-progress.md#history).

Never rebase the fork onto upstream and never squash the sync PR: the merge
commit is what `upstream.sh train` learns resolutions from
([decision](../decisions/upstream-merge-with-rerere.md)).
