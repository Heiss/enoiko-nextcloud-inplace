# AGENTS.md — the Nextcloud in-place layer

This fork makes Enoiko a drop-in replacement for a Nextcloud 35.0.4 server.
It is a **layer on top of upstream Enoiko**: everything in the root
`AGENTS.md` still applies, plus these rules.

1. **Read the bundle first.** `inplace/docs/` is an OKF v0.3 bundle
   (`index.md` lists it). Decisions are there; do not re-decide them in a PR
   without writing a new decision that supersedes the old one.
2. **Do not edit upstream files** except at a seam registered in
   `inplace/docs/progress/seams.md`. New code goes in new files (`inplace/`,
   `src/inplace/`, `.github/workflows/inplace-*.yml`). Strings of the web pages go into
   `frontend/src/lib/inplace/locales/`, not into upstream's. `just inplace
   seams` must pass.
3. **Nextcloud is the spec.** A behaviour question is settled by what the
   reference instance answers (`just inplace nc-reference-up`), not by an
   RFC or by reading Nextcloud's PHP.
4. **Measure every compatibility change** with `just inplace nc-compat`.
   A fix deletes its entries from `inplace/tests/nc-compat/known_gaps.toml`
   and regenerates the baseline (`python3 inplace/tests/nc-compat/report.py`)
   in the same commit.
5. **Record decisions and progress in OKF.** A new decision is a
   `type: Decision` concept with `status: draft`. Every
   change of substance adds a file `inplace/docs/log/<date>-<slug>.md`
   (`type: Log Entry`; copy an existing one), never a line in
   `inplace/docs/log.md`, which conflicts on every merge. Never mark anything `verified` by a `human:`
   actor — only the person does that.
6. **Upstream syncs are merges, never rebases** (`just inplace upstream-sync`,
   rerere on). Never squash a sync PR.
7. **The repository is public.** No hostnames, account names, sizes or
   other details of any real installation in code, docs or commit messages.
