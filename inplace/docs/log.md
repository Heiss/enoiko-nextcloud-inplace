# Update Log

## 2026-12-21
* **Update**: The scratch image is named `enoiko-nc-dropin` ([decision](decisions/scratch-runtime-image.md)).
* **Creation**: Decision [photo ML in pure Rust](decisions/photo-ml-in-rust.md): in-process inference by default, external worker optional by config.
* **Creation**: Decision [FROM scratch runtime image](decisions/scratch-runtime-image.md) with `inplace/docker/` (bake file reusing upstream's build, runtime stage, smoke test) and the `inplace-image` workflow.
* **Creation**: Decision [the importer is an enoiko subcommand](decisions/importer-is-an-enoiko-subcommand.md); roadmap item 3 points to it.
* **Creation**: Decision [This is a fork](decisions/why-a-fork.md) records why the layer is not merged back upstream; the top-level `README.md` gets a two-line fork notice as a new seam.

## 2026-12-20
* **Initialization**: Created the bundle under `inplace/docs/` with the five founding [decisions](decisions/), the [roadmap](progress/roadmap.md) and the [seam registry](progress/seams.md). All decisions start as `status: draft` until reviewed in the pull request that introduces them.
* **Creation**: First work item delivered: the Nextcloud compatibility suite (`inplace/tests/nc-compat/`), with golden answers recorded from Nextcloud 35.0.4 and a measured [baseline](progress/compat-baseline.md).
