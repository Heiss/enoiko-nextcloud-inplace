---
type: Roadmap
title: Roadmap to cutover
description: The ordered work items that make Enoiko a drop-in Nextcloud replacement, each one pull request, with its state.
tags: [roadmap]
status: stable
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-20T14:00:00Z" }
---

Each item is one pull request. "Measured by" names the scenarios in
`inplace/tests/nc-compat/known_gaps.toml` that must turn green; deleting
their entries is part of the item's PR.

| # | Item | State | Measured by |
|---|---|---|---|
| 0 | Compatibility suite: differential vs. Nextcloud 35.0.4, litmus on NC paths, occ shim | done | — (this is the measure) |
| 1 | Case-preserving uids: `Alice` stays `Alice` in hrefs, OCS and logins | done ([decision](../decisions/case-preserving-nc-uid.md)); pinned by `test_uid_case.py` | every `[*]` entry listing account `Alice` |
| 2 | Calendar and contact paths under `/remote.php/dav/` on the existing CalDAV/CardDAV handlers | done ([decision](../decisions/nc-dav-front.md)); creating calendars and webcal subscriptions done ([decision](../decisions/nc-calendar-subscriptions.md)) | `dav.*`, `caldav.*`, `carddav.*` |
| 3 | Nextcloud importer: accounts, OIDC links, app passwords, files with fileid and mtime, favourites, shares, calendars, contacts; dry run and delta run; as `enoiko nextcloud …` subcommands ([decision](../decisions/importer-is-an-enoiko-subcommand.md)) | accounts with their own data and old file versions done ([decision](../decisions/importer-runs-per-account.md)); shares, groups and links as the last step done ([decision](../decisions/importer-shares-last.md)); file ETags kept ([decision](../decisions/nc-etags-kept.md)); S3 primary storage, tags, reminders, calendar subscriptions, TOTP, OAuth2 clients and photo albums done; the whole move rehearsed ([playbook](../playbooks/import-from-nextcloud.md)) | `inplace/tests/nc-import/` |
| 4 | Trial run on a copy with an unchanged desktop client and an unchanged Android device | open | `tests/nextcloudcmd/` + manual checklist |
| 5 | Notes API (done, [decision](../decisions/nc-notes-api.md)) and OCS Share API (public links done, [decision](../decisions/nc-share-api.md); user shares next), then notifications (list done, [decision](../decisions/nc-file-reminders.md); push done, [decision](../decisions/nc-push.md)) and activity (steps 1 and 2 done, [decision](../decisions/nc-activity.md)); display names (done, [decision](../decisions/nc-display-names.md)); provisioning API (done, [decision](../decisions/nc-provisioning.md)), then Nextcloud's Behat suites via `occ_shim.py` | open | `notes.*`, `sharing.*`, `notifications.*` |
| 6 | File versions ✓, system tags (DAV ✓, file-list prop open), TOTP, OAuth2 clients | in progress | `files.versions` ✓ + new scenarios |
| 7 | Photo catalogue instead of an Immich import, which is not wanted: faces, tags and search by meaning on the photos in Files ([decision](../decisions/photo-ml-in-rust.md)) | in progress: index, tags, unified search and worker done; [albums over DAV](../decisions/nc-photo-albums.md) and search in the web UI and shared albums with public links done, in the web UI too; places done | `src/inplace/photos/` tests |

The current numbers per scenario are in the [baseline](compat-baseline.md).
Decisions behind the order: item 0 first so every later item is measured
from its first commit; item 1 before 2 because every DAV path contains the
uid.
