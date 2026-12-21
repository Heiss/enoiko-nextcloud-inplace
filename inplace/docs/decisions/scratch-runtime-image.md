---
type: Decision
title: The layer ships a FROM scratch runtime image
description: Why the container can run on an empty base, what it carries instead of an OS, and what it gives up compared to upstream's alpine image.
tags: [container, security, upstream]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-21T01:30:00Z" }
sources:
  - id: upstream-dockerfile
    resource: ../../../Dockerfile
    title: Upstream Dockerfile (stage `app`)
---

# Context

The point of replacing Nextcloud is to stop running a large, CVE-prone
runtime. Upstream's image is `alpine` plus ffmpeg, su-exec and a shell
entrypoint: small, but still an OS userland with a package manager's
worth of CVEs to track. The question was whether Enoiko can run on
`scratch`, an empty base, instead.

What the server needs at run time, checked against the code:

| Need | Where it comes from | In a scratch image |
|---|---|---|
| libc, loader | binary is built on `rust:alpine` for musl, which links statically (mimalloc and aws-lc are compiled in) | none needed; the build fails if this ever changes (`static-check` stage) |
| TLS trust store | sqlx, reqwest, lettre, OIDC use rustls with **native** roots | `/etc/ssl/certs/ca-certificates.crt` copied in |
| Time zones | `chrono-tz` is compiled in | `/usr/share/zoneinfo` copied in for a `TZ=` setting |
| Temp files | `std::env::temp_dir()` (uploads, transcodes, locales) | `/tmp`, mode 1777 |
| SPA, locales, themes | read from `/app/static`, `/app/static/locales`, `/app/resources/themes` | copied in, same paths as upstream |
| DNS | musl reads `/etc/resolv.conf` and `/etc/hosts` | Docker injects both |
| ffmpeg / ffprobe | video thumbnails and container probing; probed once at boot | **absent**, the features switch themselves off |
| `pg_dump` / `psql` | `enoiko backup` and the scheduled backup job | absent — but upstream's alpine image does not ship them either |
| shell | `entrypoint.sh` (chown + PUID/PGID + su-exec), `wget` HEALTHCHECK | **absent** |

# Decision

Yes, scratch works, and the layer ships it as an **additional** image:
`inplace/docker/scratch.Dockerfile`, built by
`inplace/docker/docker-bake.hcl` (`just inplace image`).

* It **reuses upstream's build unchanged**: bake builds upstream's
  `Dockerfile` up to stage `app` and hands it in as the named context
  `app`. Only the runtime stage is ours, so no upstream file changes and
  an upstream change to the compile steps arrives without a merge here.
* The image is the static binary, the SPA, the themes, the CA bundle,
  zoneinfo, `/tmp` and a two-line `passwd`. No shell, no package manager.
* It starts as uid 1001 directly (`USER 1001:1001`) and binds
  `0.0.0.0` by default.
* `.github/workflows/inplace-image.yml` builds it and boots it against
  Postgres (`inplace/docker/verify-scratch-image.sh`): no shell present,
  runs as 1001, migrates, `/ready`, `/status.php`, SPA served.

# Consequences

* **No video thumbnails** until ffmpeg is added back. The way to do that
  without giving up scratch is a statically linked ffmpeg/ffprobe copied
  into the image, set via `OXICLOUD_FFMPEG_PATH`; that is a follow-up,
  not part of this decision.
* **Face recognition as upstream builds it does not fit.** The
  `faces-onnx` feature loads ONNX Runtime with `dlopen`, which a static
  musl binary with no loader cannot do. Photo cataloguing with faces
  (a stated goal) will need either pure-Rust inference compiled in, or a
  separate worker image that is not scratch. That choice belongs to the
  photo-cataloguing decision when it is made; it is recorded here so it
  is not forgotten.
* **PUID/PGID are gone.** Operators set `user: "<uid>:<gid>"` in compose.
  A named volume is seeded from `/app/storage` (owned by 1001); a bind
  mount must already be owned by the uid the container runs as.
* **No HEALTHCHECK in the image.** Probe `GET /health` from outside
  (orchestrator HTTP probe). An in-binary probe subcommand
  (`enoiko health`) would restore it; it needs a seam in `src/cli/` and is
  left for when the layer has Rust code of its own.
* Debugging inside the container (`docker exec … sh`) is not possible;
  `docker cp`, `docker logs` and an ephemeral debug sidecar sharing the
  PID namespace are the tools instead.
* Upstream's alpine image stays buildable and unchanged; this decision
  adds an image, it does not remove one.

# Rejected alternatives

* **Patch upstream's `Dockerfile` runtime stage to scratch** — a seam in
  the file upstream changes most often among the ones we would touch, for
  no gain over a separate runtime stage.
* **Copy upstream's build stages into our own Dockerfile** — two copies
  of the toolchain and cargo cache logic that drift on every upstream
  bump.
* **`gcr.io/distroless/static`** — adds little over scratch for a fully
  static binary (CA bundle, passwd, tzdata, which we copy ourselves) and
  is one more base image to track.
