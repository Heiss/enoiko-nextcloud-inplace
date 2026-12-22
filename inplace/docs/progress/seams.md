---
type: Seam Registry
title: Seam registry
description: Every upstream file this layer changes, why, and how a merge conflict there is resolved. Checked by just inplace seams.
tags: [upstream, layout]
status: stable
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-20T14:00:00Z" }
---

`inplace/tools/upstream.sh seams` diffs the branch against its merge base
with upstream and fails on any changed file outside `inplace/` that is not
listed below. The [overlay decision](../decisions/overlay-on-upstream.md)
explains why seams are kept this small.

| File | Change | On conflict |
|---|---|---|
| `README.md` | two-line fork notice above the logo, linking `inplace/` | keep upstream's side, re-add the notice at the top |
| `justfile` | `mod? inplace` after the `default` recipe | keep upstream's side, re-add the one line |
| `CLAUDE.md` | `@inplace/AGENTS.md` include for agents | keep upstream's side, re-add the one line |
| `src/main.rs` | `inplace::start_background(..)` right before `nextcloud_routes_with_state(..)`: due reminders and calendar subscriptions | keep upstream's side, re-add the call where the Nextcloud routes are built |
| `frontend/src/lib/api/types.ts` | `FILE_REMINDER` in `NOTIFICATION_KIND` | keep upstream's side, re-add the entry |
| `frontend/src/lib/components/NotificationRow.svelte` | icon, link and text for `file_reminder` (pinned by `NotificationRow.test.ts`) | keep upstream's side, re-add the three branches |
| `frontend/src/lib/components/NotificationRow.test.ts` | new file, the test of the above | if upstream adds one of that name, move ours into it |
| `src/lib.rs` | `pub mod inplace;` after `pub mod cli;` — the Rust layer under `src/inplace/` | keep upstream's side, re-add the one line |
| `src/interfaces/nextcloud/basic_auth_middleware.rs` | `raw_username` is rebuilt from `inplace::nc_uid::resolve` (case-preserving uid) right before `NcSession` is built, then `inplace::nc_profile::warm` caches the display name | keep upstream's side, re-insert the three statements before the `NcSession` insert |
| `src/interfaces/nextcloud/session.rs` | URL `{user}` check uses `inplace::nc_uid::url_user_matches` (case-insensitive) | keep upstream's side, swap the comparison again |
| `src/infrastructure/db.rs` | `run_migrations` also applies the layer's own schema (`inplace::schema::ensure`) — layer tables are NOT in `migrations/`, because upstream pins its newest migration version in tests | keep upstream's side, re-add the call after `migrate!().run` |
| `src/interfaces/nextcloud/routes.rs` | bare `/remote.php/dav` probe route and its handler removed; `.merge(crate::inplace::routes(..))` at the end (DAV front, Notes API, OCS share API); `protected` wrapped in `map_response(inplace::files::oc_etag)`; the two `cloud/user` routes point at `inplace::ocs_user::user_info`; the three `/remote.php/webdav` routes point at `inplace::legacy_webdav` and upstream's two redirect handlers are deleted; the notifications list is `inplace::notifications::list` | keep upstream's side, delete the probe route again, re-add the merge, the `oc_etag` map and the legacy routes |
| `src/interfaces/api/handlers/caldav_handler.rs` | `.well-known/caldav` Location is `/remote.php/dav/` | keep upstream's side, change the one format string |
| `src/interfaces/api/handlers/carddav_handler.rs` | `.well-known/carddav` Location is `/remote.php/dav/` | keep upstream's side, change the one format string |
| `src/interfaces/api/policy_declarations.rs` | `DAV_AREAS` adds `/remote.php/dav/calendars` and `/remote.php/dav/addressbooks`, and `/remote.php/dav/versions`, `/remote.php/dav/systemtags` and `/remote.php/dav/systemtags-relations` to the files area; `declarations()` calls `inplace::declare_policies` and the test's `non_spec_ops()` extends with `inplace::non_spec_ops`; the two OCS notifications entries are `scopeless()` | keep upstream's side, re-add the paths and the two calls, make the notifications entries scopeless again |
| `src/interfaces/nextcloud/webdav_handler.rs` | before the method dispatch, `inplace::files::lock_refusal` (423/412 for DELETE, MOVE, PROPPATCH and MKCOL under a lock); `COPY` arm forwarding to `inplace::files::handle_copy` (native `/webdav/` COPY); `LOCK`/`UNLOCK` arm forwarding to `inplace::files::forward_lock`; `handle_options` advertises `inplace::files::NC_DAV_CLASSES` / `NC_ALLOW` (class 2); the `MKCOL` arm first asks `inplace::files::mkcol_refusal` (415 on a body, 405 over a file); `write_folder_response` / `write_file_response` each call `inplace::props::write_*_extras` after `nc:mount-type`; `has_preview` also true for `inplace::text_preview::handles`; `oc:owner-display-name` from `inplace::nc_profile::display_name_for` (both writers); both writers emit dead properties through `inplace::props::write_dead_props` (`d:` prefix) instead of upstream's `D:`-prefixed shared writer; wherever a file's ETag is shown or compared (path resolution, PROPFIND pages, PUT, PATCH, MOVE) the file passes through `inplace::nc_etags` first | keep upstream's side, re-add the lock check, the COPY and LOCK/UNLOCK arms, the OPTIONS constants, the MKCOL refusal match, the `nc_etags` calls, the two calls and the `\|\| handles(..)` |
| `src/interfaces/nextcloud/preview_handler.rs` | text/Markdown branch to `inplace::text_preview::respond` before the image-type check | keep upstream's side, re-insert the branch |
| `src/interfaces/nextcloud/trashbin_handler.rs` | dispatch maps `trash/<name>.d<ts>` through `inplace::trash::resolve_subpath`; the PROPFIND writers take an `inplace::trash::Extras` (one extra parameter each) for the href segment and the size | keep upstream's side, re-add the resolve call, the `extras` parameter and its three uses |
| `src/interfaces/nextcloud/status_handler.rs` | `productname` is `Nextcloud` and `extendedSupport: false` is added to the status.php body | keep upstream's side, change the name and re-add the key |
| `tests/api/nc_status_capabilities.hurl` | asserts `productname == "Nextcloud"` | keep upstream's side, change the one assertion |
| `tests/webdav/test_dedup_webdav_ref_count.sh` | step 6 expects ref_count 2 after an overwrite (file A + B's kept Nextcloud version); new step 6b purges B and expects 1, proving the version's reference is released | keep upstream's side, re-apply steps 6/6b and the A-only cleanup loop |
| `tests/webdav/test_nc_move_copy_delete_trash.sh` | G7 pins COPY working (201, Overwrite: F → 412) instead of upstream's 405 | keep upstream's side, re-apply the G7 block |
| `Cargo.toml`, `Cargo.lock` | `font8x8` dependency (text previews); sqlx features `mysql`, `sqlite`, `any` (importer) | take upstream's side, re-run `cargo add font8x8@0.3.1`, re-add the three sqlx features |
| `src/domain/entities/calendar_event.rs` | `from_ical` accepts an event without `SUMMARY` (empty title) and without `DTEND` (`inplace::ical::end_without_dtend`) | keep upstream's side, re-apply both; drop them if upstream accepts such events itself |
| `src/application/services/contact_service.rs` | `update_contact` passes the rebuilt vCard through `inplace::dav::vcard::keep_unknown` | keep upstream's side, re-insert the one call after `generate_vcard` |
| `src/infrastructure/services/blob_handler.rs` | every batched statement on `storage.blobs` rows locks them in hash order, so parallel uploads of the same content cannot deadlock: the three `INSERT … SELECT … FROM UNNEST` end in `ORDER BY h`, the seven `UPDATE`s select their rows with `IN (SELECT … ORDER BY hash FOR NO KEY UPDATE)` (pinned by `src/inplace/chunk_order_tests.rs`) | keep upstream's side, re-add the order to each; a new batched `UPDATE` needs it too |
| `src/cli/mod.rs` | `Domain::Nextcloud` and its dispatch arm, forwarding to `inplace::import::run` | keep upstream's side, re-add the variant and the arm |
| `src/application/services/app_password_service.rs` | `verify_basic_auth_uncached` and `delete_by_password` resolve and compare imported Nextcloud tokens through `inplace::nc_tokens`; the former also falls back to `nc_tokens::login_alias` | keep upstream's side, re-insert the calls before `resolve_secret_form`, before the hash comparison and after the user lookup |
| `src/interfaces/nextcloud/ocs_handler.rs` | the cached capabilities bodies are passed through `inplace::capabilities::extend` (notes and files_sharing blocks) | keep upstream's side, re-insert the one call before serialisation |
| `src/interfaces/nextcloud/report_handler.rs` | `write_multistatus_start` declares `xmlns:ocs`; the three REPORT/SEARCH passes send their files through `inplace::nc_etags::keep` | keep upstream's side, re-add the attribute and the three calls |
| `src/common/di.rs` | the blob handler is built `.with_reference_registry(inplace::dav::versions::reference_registry(..))`, so the collector and the consistency jobs count file versions ([decision](../decisions/nc-file-versions.md)) | keep upstream's side, re-add the call after `.with_blob_lifecycle(..)`. **Never drop it**: without it a consistency repair releases every version's reference and the collector deletes their content |
| database: `storage.files` | trigger `inplace_nc_keep_version` (layer schema step 7) on `UPDATE OF blob_hash` | no file conflict. If an upstream migration renames `blob_hash`, `size`, `mime_type`, `content_modified_at` or `content_modified_by`, or adds a second statement that changes a file's hash, revisit the trigger |
| `src/interfaces/nextcloud/mod.rs` | `X-OC-Mtime` is parsed by `inplace::files::parse_nc_mtime` and checked by `inplace::files::validate_nc_mtime` ([decision](../decisions/nc-client-mtime.md)) | keep upstream's side, swap the two calls again |
| `tests/api/nc_webdav_client_mtime.hurl` | D1 refuses `86400` and D1b accepts `946684799`, with its cleanup | keep upstream's side, re-apply D1/D1b and the cleanup |
| database: `storage.files` constraint `files_content_modified_at_floor` | relaxed to `> '1970-01-02Z'` `NOT VALID` (layer schema step 8) | no file conflict. An upstream migration that re-adds the 2000 floor fails on older rows: re-relax it in a new layer step instead |
| `.github/workflows/ci.yml` | after the two `fetch-tags: true` checkouts (spec drift jobs), a step fetches upstream's release tags, because the fork has none and `git describe` feeds the spec's version | keep upstream's side, re-add the step after each such checkout |
| `.github/workflows/inplace-nc-compat.yml` | new file, the layer's CI | never conflicts (upstream does not have it) |
| `.github/workflows/inplace-image.yml` | new file, builds and boots the `enoiko-nc-dropin` image | never conflicts (upstream does not have it) |
