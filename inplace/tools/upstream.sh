#!/usr/bin/env bash
# Keep this fork a thin layer on top of Enoiko upstream.
#
#   upstream.sh setup   add the `upstream` remote, enable rerere (once per clone)
#   upstream.sh train   rebuild rerere's cache from past upstream merges
#   upstream.sh sync    merge upstream/main into a fresh sync/upstream-<date> branch
#   upstream.sh seams   list files we changed OUTSIDE inplace/ and check each
#                       is registered in inplace/docs/progress/seams.md
#
# Why merge and not rebase, why rerere, and what a "seam" is:
# inplace/docs/decisions/upstream-merge-with-rerere.md and
# inplace/docs/decisions/overlay-on-upstream.md.
#
# rerere's cache lives in .git/rr-cache and is never pushed. `train` makes
# that harmless: every conflict we ever resolved is recorded in a merge
# commit, so replaying those merges teaches a fresh clone the same
# resolutions (the same idea as git's contrib/rerere-train.sh, which most
# distributions do not install).

set -euo pipefail

UPSTREAM_URL="${UPSTREAM_URL:-https://github.com/Enoiko/enoiko.git}"
UPSTREAM_BRANCH="${UPSTREAM_BRANCH:-main}"
ROOT="$(git rev-parse --show-toplevel)"
SEAMS="$ROOT/inplace/docs/progress/seams.md"
# Written by `just gen-openapi` from the code, never by hand. They conflict on
# nearly every sync, and no resolution but a new run is ever right.
GENERATED=(resources/gen/openapi.json frontend/src/lib/api/generated)

log() { echo "[upstream] $*"; }
die() { echo "[upstream] ERROR: $*" >&2; exit 1; }

setup() {
    if git remote get-url upstream >/dev/null 2>&1; then
        log "remote upstream: $(git remote get-url upstream)"
    else
        git remote add upstream "$UPSTREAM_URL"
        log "added remote upstream → $UPSTREAM_URL"
    fi
    git config rerere.enabled true
    # Stage what rerere resolved, so a known conflict needs no manual `git add`.
    git config rerere.autoupdate true
    # Show the merge base in conflict hunks: with an overlay the question is
    # always "what did upstream change under our seam".
    git config merge.conflictStyle zdiff3
    log "rerere enabled (autoupdate), conflictStyle=zdiff3"
}

train() {
    git config rerere.enabled true
    local orig
    orig="$(git symbolic-ref -q --short HEAD || git rev-parse HEAD)"
    [[ -z "$(git status --porcelain --untracked-files=no)" ]] || die "working tree not clean"
    local n=0
    # Every merge commit with two parents whose resolution differs from a
    # plain merge: replay it, let rerere record the preimage, then hand it
    # the committed result as the postimage.
    while read -r commit parent1 other; do
        [[ -n "$other" ]] || continue
        git checkout -q --detach "$parent1"
        # shellcheck disable=SC2086
        if git merge -q --no-commit --no-ff $other >/dev/null 2>&1; then
            git merge --abort 2>/dev/null || git reset -q --hard
            continue
        fi
        if [[ -n "$(git ls-files -u)" ]]; then
            git checkout -q "$commit" -- .
            git rerere >/dev/null
            n=$((n + 1))
        fi
        git reset -q --hard
    done < <(git rev-list --parents --merges HEAD)
    git checkout -q "$orig"
    log "replayed $n conflicted merge(s) into .git/rr-cache"
}

sync() {
    setup
    [[ -z "$(git status --porcelain --untracked-files=no)" ]] || die "working tree not clean"
    git fetch upstream "$UPSTREAM_BRANCH"
    local branch="sync/upstream-$(date +%Y-%m-%d)"
    git checkout -b "$branch"
    log "merging upstream/$UPSTREAM_BRANCH into $branch"
    if git merge --no-ff -m "Merge upstream Enoiko $(git rev-parse --short FETCH_HEAD) into the inplace layer" FETCH_HEAD; then
        log "merged cleanly"
    else
        local left generated
        generated="$(git diff --name-only --diff-filter=U -- "${GENERATED[@]}")"
        if [[ -n "$generated" ]]; then
            xargs -d '\n' git checkout -q --theirs -- <<<"$generated"
            xargs -d '\n' git add -- <<<"$generated"
            log "took upstream's side of generated files; run 'just gen-openapi' and 'git add' them before the commit"
        fi
        left="$(git diff --name-only --diff-filter=U)"
        if [[ -z "$left" ]]; then
            log "every other conflict was resolved by rerere — review, then: git commit --no-edit"
        else
            log "unresolved (rerere had no resolution for these):"
            echo "$left" | sed 's/^/    /'
            log "resolve, 'git add', 'git commit' — rerere records the resolution for next time"
        fi
        exit 1
    fi
    seams
}

seams() {
    git fetch -q upstream "$UPSTREAM_BRANCH" 2>/dev/null || die "run '$0 setup' first"
    local base changed missing=0
    base="$(git merge-base HEAD FETCH_HEAD)"
    # src/inplace/ and frontend/src/lib/inplace/ are layer territory like
    # inplace/ (overlay-on-upstream.md): upstream never writes there, so they
    # need no registration.
    changed="$(git diff --name-only "$base" HEAD -- . ':(exclude)inplace/**' ':(exclude)src/inplace/**' ':(exclude)frontend/src/lib/inplace/**')"
    if [[ -z "$changed" ]]; then
        log "no upstream file is touched — the layer is pure overlay"
        return 0
    fi
    while read -r f; do
        if grep -qF "\`$f\`" "$SEAMS"; then
            log "seam  $f"
        else
            log "UNREGISTERED  $f  — add it to inplace/docs/progress/seams.md or move the change into inplace/"
            missing=1
        fi
    done <<<"$changed"
    return "$missing"
}

case "${1:-}" in
    setup) setup ;;
    train) train ;;
    sync) sync ;;
    seams) seams ;;
    *) die "usage: $0 setup|train|sync|seams" ;;
esac
