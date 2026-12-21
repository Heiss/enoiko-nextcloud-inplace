---
type: Decision
title: Fork releases are tagged v<upstream>-nc.<n>
description: A fork release is tagged with the upstream release it builds on plus a running -nc.<n>, created on main as a GitHub release.
tags: [release, upstream]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-21T23:20:00Z" }
---

# Context

Upstream Enoiko tags its releases `v<major>.<minor>.<patch>`. Its build
derives the version from the nearest tag (`git describe`), and CI checks
that the OpenAPI spec's `info.version` matches. The fork merges upstream
releases and adds its own changes in between. It needs versions that say
both which upstream release a build is based on and which fork state it
is.

# Decision

A fork release is tagged `v<upstream>-nc.<n>`, for example `v0.11.0-nc.1`:
the upstream release last merged, then a counter that starts at 1 and
restarts with every new upstream release. It is a SemVer pre-release
suffix, so it sorts after nothing upstream ships and `git describe` still
finds a usable base.

Tags are created on `main` as GitHub releases, from the web UI or by a
maintainer. The agent environment cannot push tags. CI fetches upstream's
release tags itself (seam in `ci.yml`), so the spec version check works
without them in the fork.

The person approved the scheme on 2026-12-21.

# Consequences

The first fork release on top of upstream v0.11.0 is `v0.11.0-nc.1`. A
release changelog lists fork changes since the previous `-nc.<n>` and the
upstream release merged, if any.
