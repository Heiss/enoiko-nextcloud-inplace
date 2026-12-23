---
okf_version: "0.3"
title: Enoiko as an in-place Nextcloud replacement
description: Decisions, progress and playbooks of the layer that makes Enoiko a drop-in replacement for a Nextcloud server. Read it before changing anything under inplace/ or adding a seam into upstream code.
license: MIT
x-inplace-upstream: https://github.com/Enoiko/enoiko
---

# Decisions

* [This is a fork, not a branch waiting to be merged back](decisions/why-a-fork.md) - Why the layer is carried as a fork: upstream declines the Nextcloud plugin scope this fork exists for.
* [The layer sits on top of upstream Enoiko](decisions/overlay-on-upstream.md) - New work lives under inplace/ or in new files; upstream files change only at registered seams.
* [Upstream is merged, never rebased, with rerere](decisions/upstream-merge-with-rerere.md) - How Enoiko upstream updates come in, and how resolved conflicts are reused.
* [Nextcloud 35.0.4 is the specification](decisions/nextcloud-35-is-the-spec.md) - What "drop-in" means, and which reference instance settles a disagreement.
* [Compatibility is tested by comparison with Nextcloud](decisions/compat-test-strategy.md) - Differential golden answers, litmus against the reference, Behat and real clients later.
* [The layer ships a FROM scratch runtime image](decisions/scratch-runtime-image.md) - Why the container runs on an empty base, what it carries instead of an OS, and what it gives up.
* [The Nextcloud importer is a subcommand of the enoiko binary](decisions/importer-is-an-enoiko-subcommand.md) - The import runs as `enoiko nextcloud …` CLI calls, not as a separate script.
* [Accounts are imported one at a time, whole or not at all](decisions/importer-runs-per-account.md) - How `enoiko nextcloud import` works: per account, switched on only when complete, restartable, file ids and instance id kept.
* [Shares come last, once, and never with more rights than before](decisions/importer-shares-last.md) - How `enoiko nextcloud shares` brings groups, shares, public links and shared calendars after the accounts, and what it leaves out.
* [What the importer leaves behind, and why](decisions/importer-leaves-behind.md) - every table and user setting that does not come over, with the reason.
* [Single sign-on finds the account Nextcloud gave the person](decisions/nc-oidc-sign-in.md) - Imported accounts are found by user_oidc's own rule, the provider's settings and callback come over, nobody gets a second account.
* [While accounts move one by one, Enoiko stands in front and passes the rest to Nextcloud](decisions/nc-routing-during-the-move.md) - Proposal, not built: moved and unmoved accounts under one host name.
* [Unchanged files keep the ETag they had in Nextcloud](decisions/nc-etags-kept.md) - Why the importer records file ETags, so desktop clients do not download everything again.
* [Nextcloud app passwords keep working](decisions/nc-app-passwords-keep-working.md) - Imported app passwords hold Nextcloud's token digest and are checked with its secret.
* [Contacts are read back as they were written](decisions/nc-vcards-as-written.md) - The Nextcloud DAV front answers with the stored vCard, 4.0 converted to 3.0 on demand.
* [File reminders end in an Enoiko notification that Nextcloud clients read too](decisions/nc-file-reminders.md) - The files_reminders API, how due reminders are sent, and the Nextcloud notification list.
* [Reminders are set in Enoiko's web interface as in Nextcloud's](decisions/nc-reminders-web.md) - "Set reminder" with Nextcloud's presets, on the same table as the apps.
* [Nextcloud's links to files lead to Enoiko's pages](decisions/nc-file-links.md) - /f/<file id> as a page, /apps/files/… redirected to it.
* [A subscribed web calendar is an Enoiko calendar the server keeps up to date](decisions/nc-calendar-subscriptions.md) - Creating calendars and webcal subscriptions over DAV; feeds are fetched from public addresses only.
* [Shared calendars and address books keep their Nextcloud address](decisions/nc-shared-collections.md) - `<uri>_shared_by_<owner>` in the recipient's home, with their own name and colour; removing one hides it for them only.
* [Nextcloud's app config is a store](decisions/nc-app-config.md) - Administrator settings by Nextcloud's keys in `inplace.nc_appconfig`, changed through provisioning_api's config endpoints; share expiry reads them.
* [Order, visibility, transparency and time zone of a calendar are kept](decisions/nc-calendar-settings.md) - stored per account, also on calendars shared with it.
* [Clients are answered in the account's language](decisions/nc-language.md) - activities, notifications, the dashboard and the names of its own collections are worded as Nextcloud words them.
* [Photo ML runs as pure-Rust inference in the binary](decisions/photo-ml-in-rust.md) - Face recognition and semantic search run inside the static binary by default; an external ML worker is optional by config.
* [HEIC and AVIF are decoded by heifer, once it is measured](decisions/heic-and-avif.md) - Which decoder could give iPhone photos previews, faces and tags, what is checked about it and what is not.
* [Photo albums are lists of files in the layer's own tables](decisions/nc-photo-albums.md) - Albums under /remote.php/dav/photos, authorized on every read; what differs from Nextcloud and what is missing.
* [Decisions and progress are written in OKF v0.3](decisions/okf-for-decisions-and-progress.md) - Conventions this bundle follows: types, lifecycle, who verifies.

# Progress

* [Roadmap to cutover](progress/roadmap.md) - The ordered work items, each one PR, with status.
* [Compatibility baseline](progress/compat-baseline.md) - Which Nextcloud behaviours Enoiko matches today, per scenario.
* [Seam registry](progress/seams.md) - Every upstream file this layer changes, and why.

# Playbooks

* [Run the compatibility suite](playbooks/run-compat-suite.md) - Compare Enoiko with Nextcloud 35.0.4, re-record the reference.
* [Move accounts from Nextcloud](playbooks/import-from-nextcloud.md) - The whole move in order: import early, try accounts out, a short run at the switch, shares last.
* [Run the photo catalogue](playbooks/photo-catalogue.md) - Fetch the models, switch faces on, follow the first scan, move the models to a worker.
* [Merge an Enoiko upstream update](playbooks/upstream-sync.md) - Fetch, merge with rerere, check the seams.

# History

* [Log](log.md) - What changed up to 2026-12-22. Later entries are one file each in `log/`; `just inplace log` prints everything as one log.
