# Update Log

## 2026-12-22
* **Update**: MKCOL on `/remote.php/dav/files/` answers 405 over an existing file (upstream created a same-named folder beside it) and 415 to a request body, via `inplace::files::mkcol_refusal` (seam in the Nextcloud WebDAV dispatch); litmus `basic` expected to match, pinned by `test_mkcol.py`. CI now prints the litmus output, which an xfailed suite otherwise hides.

## 2026-12-21
* **Update**: The OCS share API also creates, changes and revokes user shares (`shareType=0`) through upstream's grant handlers; [decision](decisions/nc-share-api.md) updated, pinned by `test_shares.py`. `shared_with_me` stays empty until shared items appear in the recipient's Nextcloud tree.
* **Update**: Capabilities advertise the layer's Notes API (`notes.api_version` 1.3) and the OCS share API (`files_sharing.api_enabled`, public links on, the rest explicitly off), via one seam in `ocs_handler.rs`; pinned by `test_capabilities.py`. `core.capabilities` now differs only in apps the fork does not have.
* **Creation**: Decision [Calendar objects keep the VCALENDAR header their client sent](decisions/nc-calendar-headers.md); `caldav.event-roundtrip` matches, pinned by `test_calendar_header.py`.
* **Creation**: Decision [Fork releases are tagged v<upstream>-nc.<n>](decisions/release-tags.md), approved by the person.
* **Creation**: Decision [The OCS share API is a front over upstream's share links](decisions/nc-share-api.md): public links over `ShareService` (`src/inplace/shares.rs`); `sharing.list` matches, pinned by `test_shares.py`. `sharing.public-link` waits on whether app passwords may write shares.
* **Creation**: Decision [App passwords reach the caller's own notifications](decisions/nc-notifications-for-app-passwords.md), chosen by the person: the OCS notifications endpoints are scopeless; `notifications.list` matches, pinned by `test_notifications.py`. Baseline 38 of 48.
* **Creation**: Decision [The Notes API serves notes as plain files](decisions/nc-notes-api.md): Notes API v1 (`src/inplace/notes.rs`); `notes.list` and `notes.settings` match, writes pinned by `test_notes.py`. Baseline 36 of 48. The layer's routes and policy declarations are now reached through one aggregator each (`inplace::routes`, `inplace::declare_policies`).
* **Update**: litmus `copymove` passes on `/remote.php/dav/files/` since COPY is forwarded to native WebDAV (seen in CI; litmus is not installed in the agent sandbox).
* **Update**: Upstream Enoiko `main` (v0.11.0 + 3) merged into the layer without conflicts. Tags cannot be pushed from the agent environment, so CI's spec drift jobs fetch upstream's release tags themselves (seam in `ci.yml`). Baseline after the merge: 32 of 48.
* **Creation**: Decision [status.php reports Nextcloud](decisions/nc-productname.md), chosen by the person; `core.status` matches.
* **Update**: `status.php` answers `extendedSupport: false` (one-line seam, pinned by `test_status.py`); `core.status` differs only in `productname`, left to the person to decide.
* **Creation**: Decision [Nextcloud display names live in a layer table](decisions/nc-display-names.md): display names in OCS, principal and file owner, and `cloud/user` in Nextcloud's full shape; `core.user`, `dav.principal-discovery` (Alice) and `files.put-propfind` (Alice) match, pinned by `test_display_name.py`.
* **Creation**: Decision [Trash items carry Nextcloud's names](decisions/nc-trash-names.md): `<name>.d<ts>` hrefs (UUID kept on a collision and always accepted) and real sizes; `files.trashbin` matches, pinned by `test_trash_names.py`.
* **Update**: `/remote.php/webdav/` serves the tree in place (hrefs and `Destination` mapped, `src/inplace/legacy_webdav.rs`) instead of a 301 that WebDAV clients do not follow; `files.propfind-legacy-webdav` matches, pinned by `test_legacy_webdav.py`.
* **Creation**: Decision [Nextcloud file properties and text previews come from the layer](decisions/nc-file-props-and-text-previews.md): the missing file props, text/Markdown previews and `OC-ETag` on GET; `files.propfind-root`, `files.chunked-v2`, `files.move-copy` and `files.put-propfind` (bob) match, baseline 15 → 22 of 48.
* **Update**: Two file-surface gaps closed (item 5 of the roadmap): the favourites `REPORT` is well-formed XML again (missing `xmlns:ocs`), and `COPY` on `/remote.php/dav/files/` is forwarded to the native WebDAV implementation (`src/inplace/files.rs`), so `files.favorites` matches and `files.move-copy` differs only in file properties. Two new one-line seams.
* **Creation**: Roadmap item 2 done: Decision [Nextcloud's DAV tree is a front](decisions/nc-dav-front.md). Discovery, principals, calendar and address-book homes under `/remote.php/dav/`; baseline 2 → 13 of 48. Also fixed a suite bug: nested multistatus values compared tuples with lists and failed identical answers without a diff.
* **Creation**: Roadmap item 1 done: Decision [Nextcloud uids keep their case](decisions/case-preserving-nc-uid.md); `Alice` now comes back as `Alice` in OCS and hrefs (`src/inplace/nc_uid.rs`, four code seams; tables via the layer's own migrator in `src/inplace/schema.rs`). The remaining `Alice`-only differences are display names (item 5).
* **Update**: The scratch image is named `enoiko-nc-dropin` ([decision](decisions/scratch-runtime-image.md)).
* **Creation**: Decision [photo ML in pure Rust](decisions/photo-ml-in-rust.md): in-process inference by default, external worker optional by config.
* **Creation**: Decision [FROM scratch runtime image](decisions/scratch-runtime-image.md) with `inplace/docker/` (bake file reusing upstream's build, runtime stage, smoke test) and the `inplace-image` workflow.
* **Creation**: Decision [the importer is an enoiko subcommand](decisions/importer-is-an-enoiko-subcommand.md); roadmap item 3 points to it.
* **Creation**: Decision [This is a fork](decisions/why-a-fork.md) records why the layer is not merged back upstream; the top-level `README.md` gets a two-line fork notice as a new seam.

## 2026-12-20
* **Initialization**: Created the bundle under `inplace/docs/` with the five founding [decisions](decisions/), the [roadmap](progress/roadmap.md) and the [seam registry](progress/seams.md). All decisions start as `status: draft` until reviewed in the pull request that introduces them.
* **Creation**: First work item delivered: the Nextcloud compatibility suite (`inplace/tests/nc-compat/`), with golden answers recorded from Nextcloud 35.0.4 and a measured [baseline](progress/compat-baseline.md).
