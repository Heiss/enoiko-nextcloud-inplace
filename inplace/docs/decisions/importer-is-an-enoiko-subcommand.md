---
type: Decision
title: The Nextcloud importer is a subcommand of the enoiko binary
description: The import runs as `enoiko nextcloud …` CLI calls of the server binary, not as a separate script or tool.
tags: [importer, cli, container]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-21T01:30:00Z" }
---

# Context

[Roadmap](../progress/roadmap.md) item 3 is the Nextcloud importer. It
has to run where the server runs, including the
[scratch image](scratch-runtime-image.md), which has no shell, no Python
and no package manager. Upstream already bundles its operator toolbox
into the one binary (`enoiko backup …`, `enoiko migrate …`,
`enoiko user …`; see `src/cli/mod.rs`).

# Decision

The importer is a set of **CLI subcommands of the `enoiko` binary**, under
one domain `enoiko nextcloud …`, following upstream's `src/cli/`
pattern. Nothing about it is a separate script.

* Code lives in new files under `src/inplace/`; the only upstream change
  is the seam that registers the `Nextcloud` domain in `src/cli/mod.rs`
  (registered in the [seam registry](../progress/seams.md) when the
  importer lands).
* It runs inside the shipped image unchanged:
  `docker run --rm --env-file … <image> enoiko nextcloud import …`.
* Shape of the commands follows what is already decided about the
  migration: one account at a time first (each with its own data), then
  shares and other cross-user state in a separate, final step; every step
  has a dry run and can be re-run from scratch against a fresh Enoiko
  database.
* Reading the Nextcloud database (MariaDB/MySQL, PostgreSQL, SQLite) and
  the data directory or S3 primary storage happens inside the binary;
  no `occ`, no PHP.

The exact command names are designed with the importer itself; this
decision fixes only where it lives.

# Consequences

* A MySQL driver becomes a dependency of the binary (sqlx `mysql`
  feature), which is a `Cargo.toml` seam.
* The importer is tested with the same Rust test setup as the rest of
  the crate, against a seeded Nextcloud database (importer test plan,
  roadmap item 3).

# Rejected alternatives

* **Python or shell script around `occ` and SQL** — needs PHP or an
  interpreter next to the server, which the scratch image does not have
  and which the move away from PHP is meant to remove.
* **A second binary** — upstream folded its helper bins into `enoiko`
  (v0.9.0) for the same reason: one artefact to build, ship and version.
