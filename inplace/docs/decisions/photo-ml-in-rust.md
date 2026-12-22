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

Implemented in `src/inplace/photos/` (2026-12-22); how to run it is in the
[playbook](../playbooks/photo-catalogue.md).

# How it works

* **Queue.** A trigger on `storage.files` queues every new or changed
  photo (layer schema step 200), whichever way it arrives, the importer
  included. New photos come before the existing library. The queue only
  fills while the catalogue is on.
* **Per content.** An analysis is stored by content hash, so a copy costs
  no second look.
* **Faces** go into upstream's `faces.faces` and are grouped by upstream's
  `PeopleService`, so the People view works unchanged. They need
  `OXICLOUD_ENABLE_FACES`, which stays off by default: it is biometric
  data. After a change of models a face at the same place keeps its person.
* **Tags** are ordinary [system tags](nc-system-tags.md). A tag that
  someone takes off is not set again until the photo itself changes.
* **Search** finds photos by word (tags, names of people, file names) and
  by meaning, and merges both lists. It is one more provider in
  Nextcloud's unified search. The scope is the photo timeline's, checked
  by the last query of every search.

# Engine: `tract`

`tract` 0.23 runs every model below without changes and gives ONNX
Runtime's numbers to four or five digits. One core of the test machine
(x86-64-v2 build) needs, against ONNX Runtime on one thread:

| Model | tract | ONNX Runtime |
|---|---|---|
| CLIP ViT-B/32 image, full precision | 160 ms | 120 ms |
| CLIP ViT-B/32 text, full precision | 125 ms | 75 ms |
| YuNet 640 × 640 | 66 ms | 16 ms |
| SFace | 44 ms | 33 ms |
| SCRFD 500M | 64 ms | 24 ms |
| ArcFace MobileFaceNet | 40 ms | 18 ms |

`candle` was not tried: it needs each architecture written in Rust, and
upstream's own research found an operator missing for SCRFD.

Models
are loaded at first use and dropped after five idle minutes. The first
compile of `tract` takes several minutes; later builds have it cached.

# Models

Chosen with `enoiko photos fetch-models` and pinned by SHA-256
(`src/inplace/photos/ml/catalog.rs`).

* **Faces: YuNet + SFace** by default, free for any use. InsightFace's
  `buffalo_s` can be chosen; its weights are for non-commercial use only.
  Both separated all 300 pairs of a small public test set (38 same, 262
  different people) at the threshold upstream uses, but for one missed
  pair with `buffalo_s`. That set is easy: adults, frontal, good light.
* **Search and tags: CLIP ViT-B/32**, by default with 4-bit weights for
  photos and sentence-transformers' multilingual text encoder with 8-bit
  weights (`clip-vit-b32-multi-small`). OpenAI's own files at full precision
  can be chosen (`clip-vit-b32-en`). Both sets share one image encoder, so
  their photo vectors are compared with each other's sentences.

# Small machines

The default has to run on the CPU of a Raspberry Pi or an Intel J4105.
Measured on 437 photos of COCO val2017, with one caption each for 62 of them
and its translation into German; "in the first 5" is how often the photo the
caption belongs to is among the first five hits:

| | full precision | default |
|---|---|---|
| Download with faces | 646 MB | 242 MB |
| Image encoder in memory | 694 MB | 138 MB |
| Worker's peak, three photos at a time | 836 MB | 313 MB |
| English caption in the first 5 | 84 % | 79 % |
| German caption in the first 5 | 32 % | 76 % |
| Right tags / tags per photo | 93 % / 1.2 | 93 % / 1.2 |

62 captions tell 32 % from 76 %, not 84 % from 79 %.

A J4105 has no AVX. With `tract`'s AVX code switched off, one core of the
test machine (a 2.1 GHz Xeon) needs:

| Step | AVX-512 | no AVX |
|---|---|---|
| Image encoder | 131 ms | 929 ms |
| YuNet | 53 ms | 121 ms |
| SFace, per face | 39 ms | 95 ms |
| Sentence | 37 ms | 383 ms |

That is somewhat over a second per photo, before decoding. A J4105 core is
slower than this one; two to three seconds per photo is an estimate, not a
measurement, and nothing was run on a Raspberry Pi. The 145 tag sentences are
encoded once per start, about a minute without AVX.

Tried and left out: 8-bit image encoders are 2.5 times as fast with AVX-512
but no faster without AVX, larger and less exact. OpenAI's text encoder at 8
bits loses quality. TinyCLIP ViT-8M/16 (24 MB in all) keeps up in English but
finds 35 % of the German captions. MobileCLIP's weights are under a
research licence.

# Tags

145 labels with a German and an English name
(`src/inplace/photos/ml/vocabulary.rs`). A label is given when it takes at
least 20 % of the photo's likeness over all labels and the similarity is
at least 0.22. On 437 photos of COCO val2017, for the labels that have a
COCO category:

| least share | right | tags per photo | photos without a tag |
|---|---|---|---|
| 10 % | 86 % | 1.6 | 1 % |
| **20 %** | **91 %** | **1.2** | **4 %** |
| 30 % | 94 % | 1.0 | 10 % |

# Not covered

* **HEIC and AVIF**: there is no decoder for them (upstream's decision on
  HEIC, `docs/plan/Photos-People-Places.md` § 0.6). Such photos are
  counted as refused. Nextcloud's iOS app can upload as JPEG.
* **Videos.**
* **Whole-library numbers.** The 10 000-user target is not measured. A
  search compares the caller's photos one by one, from a cache of half a
  kilobyte per photo.

# Consequences

* The in-process adapter must be bounded (a job queue with a concurrency
  limit, as upstream's background jobs are) so a library scan cannot
  starve request handling on a small server.
* Both adapters produce the same embeddings for the same model, so
  switching between them does not invalidate stored vectors; a model
  change does, and queues the whole library again.
* Upstream's `faces-onnx` stays as upstream wrote it; this layer adds its
  own adapter rather than changing upstream's.

# Rejected alternatives

* **Worker container as the default** — one more container to run and
  update for every installation, for a speed-up a small installation
  does not need.
* **Dynamic ONNX Runtime in the main image** — gives up the scratch image
  for the sake of one feature.
