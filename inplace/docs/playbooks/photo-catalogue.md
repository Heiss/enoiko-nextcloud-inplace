---
type: Playbook
title: Run the photo catalogue
description: Fetch the models, switch faces on, follow the first scan, and move the models to a worker; every setting and what to check when photos are missing.
tags: [photos, ml]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-22T06:30:00Z" }
---

Photos stay where they are in Files. The catalogue reads them and adds
faces, tags and search ([decision](../decisions/photo-ml-in-rust.md)).

# Switch it on

1. Fetch the models once (about 240 MB). They go to `.photo-models` in the
   storage directory:

   ```bash
   enoiko photos fetch-models
   # in the container
   docker compose run --rm enoiko enoiko photos fetch-models
   ```

   `--faces insightface-buffalo-s` takes InsightFace's models instead.
   Their weights are for **non-commercial use only**.
   `--clip clip-vit-b32-en` takes the full-precision models (about 610 MB,
   English sentences only). Changing between the two re-analyses nothing.
2. For faces, set `OXICLOUD_ENABLE_FACES=true`. It is off by default
   because faces are biometric data: ask the people who use the server.
3. Restart. The server log says `photo catalogue started`.

The first scan runs in the background, new uploads first; `enoiko photos
status` shows how far it is. One core with AVX2 does one to two photos a
second with faces. A processor without AVX, such as an Intel J4105, needs
seconds per photo ([numbers](../decisions/photo-ml-in-rust.md#small-machines)):
ten thousand photos are a night's work there. The models take about 0.4 GB
of memory with one photo at a time (0.5 GB for a moment while they load), and
none while idle: they are dropped after five minutes, and the memory goes back with
`MIMALLOC_PURGE_DELAY=0`, which the images set. When the queue is empty, faces
are grouped; a person needs at least
three photos.

# Use it

* **Search** in a Nextcloud app or the unified search: "Strand", the name
  of a person, or a sentence. Results are under "Photos". In Enoiko's photo
  view there is a tab "Search" for the same. A photo has to match more than
  half of the words that say something; a sentence is also compared with what
  is in the picture.
* **Tags** are ordinary Nextcloud tags. Take a wrong one off and it stays
  off.
* **People** are in Enoiko's photo view, where they get their names.

# Settings

| Variable | Default | |
|---|---|---|
| `ENOIKO_PHOTO_ML` | `builtin` | `worker`: another process runs the models. `off` |
| `ENOIKO_PHOTO_ML_MODELS` | `<storage>/.photo-models` | model directory |
| `ENOIKO_PHOTO_ML_THREADS` | a quarter of the cores | photos analysed at the same time |
| `ENOIKO_PHOTO_ML_TAGS` | `OXICLOUD_DEFAULT_LOCALE` | `de`, `en` or `off` |
| `ENOIKO_PHOTO_ML_WORKER_URL` | | where the worker is |
| `ENOIKO_PHOTO_ML_WORKER_TOKEN` | | shared secret, at least 16 characters |
| `OXICLOUD_ENABLE_FACES` | `false` | look for faces |

# Move the models to a worker

The worker is the same binary. It needs the model directory and the token,
no database:

```bash
ENOIKO_PHOTO_ML_WORKER_TOKEN=… ENOIKO_PHOTO_ML_MODELS=/models \
  enoiko photos worker --listen 0.0.0.0:8090
```

On the server, set `ENOIKO_PHOTO_ML=worker`, the URL and the same token.
With the same models nothing is analysed again. The connection carries
whole photos: use a private network or HTTPS. While the worker is away,
photos wait and lose no attempt.

A worker for a GPU can be any program that speaks the three requests
described at `PhotoAnswer` in `src/inplace/photos/analyzer.rs`.

# When something is missing

* `enoiko photos try photo.jpg` shows what the models make of a file.
* `refused` in the status counts photos no decoder here can read, HEIC and
  AVIF above all.
* `enoiko photos reindex` goes through the library again, those included.
