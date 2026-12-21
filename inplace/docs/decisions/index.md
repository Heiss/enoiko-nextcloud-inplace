# Decisions

* [This is a fork, not a branch waiting to be merged back](why-a-fork.md) - Why the layer is carried as a fork: upstream declines the Nextcloud plugin scope this fork exists for.
* [The layer sits on top of upstream Enoiko](overlay-on-upstream.md) - New work lives under inplace/ or in new files; upstream files change only at registered seams.
* [Upstream is merged, never rebased, with rerere](upstream-merge-with-rerere.md) - How upstream updates come in and how resolved conflicts are reused.
* [Nextcloud 35.0.4 is the specification](nextcloud-35-is-the-spec.md) - What "drop-in" means and which instance settles a disagreement.
* [Compatibility is tested by comparison with Nextcloud](compat-test-strategy.md) - Differential golden answers, litmus against the reference, Behat and real clients later.
* [Decisions and progress are written in OKF v0.3](okf-for-decisions-and-progress.md) - Conventions this bundle follows.
* [The layer ships a FROM scratch runtime image](scratch-runtime-image.md) - Why the container runs on an empty base, what it carries instead of an OS, and what it gives up.
* [The Nextcloud importer is a subcommand of the enoiko binary](importer-is-an-enoiko-subcommand.md) - The import runs as `enoiko nextcloud …` CLI calls, not as a separate script.
* [Photo ML runs as pure-Rust inference in the binary](photo-ml-in-rust.md) - Face recognition and semantic search run inside the static binary by default; an external ML worker is optional by config.
