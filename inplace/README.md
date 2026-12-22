# Enoiko as an in-place Nextcloud replacement

This directory is the layer this fork adds on top of
[Enoiko](https://github.com/Enoiko/enoiko): everything needed so that a
Nextcloud server can be swapped for Enoiko with no change on any client.

Upstream Enoiko deliberately does not mirror Nextcloud's plugin ecosystem.
This fork does the opposite on purpose: it is an opinionated Nextcloud —
Enoiko's small stack and fast startup, plus the Nextcloud APIs and a chosen
set of Nextcloud apps (notes, photos, tasks, versions, …) built into the
source. The goal is that every official Nextcloud client — desktop sync,
the Files, Notes and Photos apps on Android and iOS, and so on — works
against it unchanged, making this the way to opt out of PHP without
touching a single client. How close that is today is measured, not
claimed: see the [compatibility baseline](docs/progress/compat-baseline.md).
Not every app or idea gets in.
That scope is why this stays a fork rather than being merged back:
[decision](docs/decisions/why-a-fork.md).

| Path | What |
|---|---|
| [`docs/`](docs/index.md) | Decisions, roadmap and playbooks — an [OKF v0.3](https://okf.md/spec/) bundle |
| [`tests/nc-compat/`](tests/nc-compat/README.md) | Does Enoiko answer like Nextcloud 35.0.4? Differential + litmus suite |
| [`tools/upstream.sh`](tools/upstream.sh) | Merge Enoiko upstream (rerere), check the seams |
| [`tools/log.py`](tools/log.py) | Print the layer's history (`docs/log/`, one file per entry) as one log |
| [`justfile`](justfile) | `just inplace <recipe>` |
| [`AGENTS.md`](AGENTS.md) | Rules for coding agents working on the layer |

Start with the [roadmap](docs/progress/roadmap.md) and the
[compatibility baseline](docs/progress/compat-baseline.md).

```sh
just inplace upstream-setup   # once per clone
just inplace nc-compat        # compare Enoiko with Nextcloud 35.0.4
just inplace upstream-sync    # bring in an upstream update
```
