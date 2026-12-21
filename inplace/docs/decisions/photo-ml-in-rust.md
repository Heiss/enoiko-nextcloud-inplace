---
type: Decision
title: Photo ML runs as pure-Rust inference in the binary; a worker is optional
description: Face recognition and CLIP-style semantic search run inside the static enoiko binary by default; an external ML worker can be switched on by configuration.
tags: [photos, ml, container]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-21T01:15:00Z" }
---

# Context

Photos live in Files and are catalogued automatically: previews, face
recognition, automatic tags and semantic search (bag of words and
CLIP-style embeddings), usable from the Nextcloud Photos app. Upstream's
face analyzer (`faces-onnx`) loads ONNX Runtime with `dlopen`, which the
[scratch runtime image](scratch-runtime-image.md) cannot do: the binary
is static and the image has no loader and no shared libraries.

Two ways keep the feature:

* inference in pure Rust (for example `tract` or `candle`), compiled into
  the static binary, on the CPU;
* a separate ML worker container, as Immich does, which may use a GPU.

# Decision

Chosen by the person who owns this fork (2026-12-21); recorded here as
`draft` until they mark it verified.

* **Default: pure-Rust inference inside the `enoiko` binary.** Face
  detection/embedding and CLIP image/text embeddings run in-process on
  the CPU. The main image stays `FROM scratch`, and a deployment is one
  container plus Postgres.
* **Optional: an external ML worker, switched on by configuration.** The
  analysis sits behind one port with two adapters, in-process and remote
  worker; a config setting selects the worker for installations that
  want a GPU or want to keep ML load off the server process. The worker
  image need not be scratch.
* Models are files, not part of the binary: loaded from a configured
  directory (or a volume), so updating a model does not need a rebuild.

This is a decision only; nothing is implemented yet. The crate choice
(`tract`, `candle`, …) is made with the implementation, measured on the
target model set.

# Consequences

* The in-process adapter must be bounded (a job queue with a concurrency
  limit, as upstream's background jobs are) so a library scan cannot
  starve request handling on a small server.
* Both adapters produce the same embeddings for the same model, so
  switching between them does not invalidate stored vectors; a model
  change does, and is handled as a re-index job.
* Upstream's `faces-onnx` stays as upstream wrote it; this layer adds its
  own adapter rather than changing upstream's.

# Rejected alternatives

* **Worker container as the default** — one more container to run and
  update for every installation, for a speed-up a small installation
  does not need.
* **Dynamic ONNX Runtime in the main image** — gives up the scratch image
  for the sake of one feature.
