# Decisions

* [This is a fork, not a branch waiting to be merged back](why-a-fork.md) - Why the layer is carried as a fork: upstream declines the Nextcloud plugin scope this fork exists for.
* [The layer sits on top of upstream Enoiko](overlay-on-upstream.md) - New work lives under inplace/ or in new files; upstream files change only at registered seams.
* [Upstream is merged, never rebased, with rerere](upstream-merge-with-rerere.md) - How upstream updates come in and how resolved conflicts are reused.
* [Nextcloud 35.0.4 is the specification](nextcloud-35-is-the-spec.md) - What "drop-in" means and which instance settles a disagreement.
* [Compatibility is tested by comparison with Nextcloud](compat-test-strategy.md) - Differential golden answers, litmus against the reference, Behat and real clients later.
* [Decisions and progress are written in OKF v0.3](okf-for-decisions-and-progress.md) - Conventions this bundle follows.
* [The layer ships a FROM scratch runtime image](scratch-runtime-image.md) - Why the container runs on an empty base, what it carries instead of an OS, and what it gives up.
* [The Nextcloud importer is a subcommand of the enoiko binary](importer-is-an-enoiko-subcommand.md) - The import runs as `enoiko nextcloud …` CLI calls, not as a separate script.
* [Accounts are imported one at a time, whole or not at all](importer-runs-per-account.md) - How `enoiko nextcloud import` works: per account, switched on only when complete, restartable, file ids and instance id kept.
* [Shares come last, once, and never with more rights than before](importer-shares-last.md) - How `enoiko nextcloud shares` brings groups, shares, public links and shared calendars after the accounts, and what it leaves out.
* [What the importer leaves behind, and why](importer-leaves-behind.md) - every table and user setting that does not come over, with the reason.
* [Single sign-on finds the account Nextcloud gave the person](nc-oidc-sign-in.md) - Imported accounts are found by user_oidc's own rule, the provider's settings and callback come over, nobody gets a second account.
* [While accounts move one by one, Enoiko stands in front and passes the rest to Nextcloud](nc-routing-during-the-move.md) - Proposal, not built: moved and unmoved accounts under one host name.
* [Unchanged files keep the ETag they had in Nextcloud](nc-etags-kept.md) - Why the importer records file ETags, so desktop clients do not download everything again.
* [Nextcloud app passwords keep working](nc-app-passwords-keep-working.md) - Imported app passwords hold Nextcloud's token digest and are checked with its secret.
* [Contacts are read back as they were written](nc-vcards-as-written.md) - The Nextcloud DAV front answers with the stored vCard, 4.0 converted to 3.0 on demand.
* [Photo ML runs as pure-Rust inference in the binary](photo-ml-in-rust.md) - Face recognition and semantic search run inside the static binary by default; an external ML worker is optional by config.
* [HEIC and AVIF are decoded by heifer, once it is measured](heic-and-avif.md) - Which decoder could give iPhone photos previews, faces and tags, what is checked about it and what is not.
* [Photo albums are lists of files in the layer's own tables](nc-photo-albums.md) - Albums under /remote.php/dav/photos, authorized on every read; what differs from Nextcloud and what is missing.
* [The photo page has an archive, chosen folders and this day in earlier years](photo-library.md) - in the layer's tables until upstream ships its own.
* [Photo sizes are measured, videos get stills and dates, live photos stay together](nc-photo-facts.md) - What the photo clients are told about pictures and videos; how to add ffmpeg to the image.
* [Previews in Nextcloud's sizes, for every address a client asks at](nc-previews.md) - One size rule for ids, paths, versions, trash and links; why no previewgenerator is needed.
* [Nextcloud uids keep their case in a layer table](case-preserving-nc-uid.md) - Mixed-case uids are stored per migrated account in inplace.nc_uids and echoed on the Nextcloud surface.
* [Nextcloud's DAV tree is a front over upstream's CalDAV/CardDAV](nc-dav-front.md) - Discovery and collection listings rendered by the layer; object requests forwarded to upstream with hrefs mapped.
* [A failed WebDAV request says why in Sabre's words](nc-dav-errors.md) - `d:error` documents, the sign-in challenge, headers and dates.
* [A folder can be downloaded as a ZIP file](nc-folder-archive.md) - one's own or behind a link, streamed, no TAR.
* [Checksums are kept with the content they were sent for](nc-checksums.md) - `OC-Checksum` on upload, download and in listings.
* [Folders have their real size](nc-folder-sizes.md) - added up once per change, not per listing.
* [Smaller answers of the files tree](nc-files-details.md) - dates set afterwards, favourites per folder, refused names, incomplete uploads, share marks.
* [WebDAV SEARCH for the apps' media tab, search and favourites](nc-dav-search.md) - basicsearch at /remote.php/dav/ in SQL over the caller's drive; each result rendered by a PROPFIND.
* [Nextcloud file properties and text previews come from the layer](nc-file-props-and-text-previews.md) - Missing file props answered with the reference values; text/Markdown previews drawn with a bitmap font; OC-ETag on GET.
* [Bulk upload of small files in one request](nc-bulk-upload.md) - POST /remote.php/dav/bulk as dav.bulkupload 1.0; each part written through the Nextcloud WebDAV handler.
* [Deleted folders open, and give back one thing at a time](nc-trash-bin.md) - PROPFIND, GET, MOVE and DELETE inside trash items, over upstream's trash of whole items.
* [Trash items carry Nextcloud's names](nc-trash-names.md) - <name>.d<ts> hrefs, UUID on collisions and always accepted, real sizes.
* [Nextcloud display names live in a layer table](nc-display-names.md) - inplace.nc_profiles; OCS cloud/user in full shape; principal and owner display names.
* [status.php reports Nextcloud as the product name](nc-productname.md) - productname "Nextcloud", as the reference; chosen by the person.
* [The Notes API serves notes as plain files](nc-notes-api.md) - Notes API v1; a note is a file in Notes/, its id the file id; writes through the Nextcloud WebDAV handler.
* [Direct editing of text files from the apps, with a plain editor page](nc-direct-editing.md) - directEditing API, one-time link, one-file editing session.
* [App passwords reach the caller's own notifications](nc-notifications-for-app-passwords.md) - OCS notifications and push are scopeless, as in Nextcloud; the app-password ceiling is unchanged. Chosen by the person.
* [The OCS share API is a front over upstream's share links](nc-share-api.md) - files_sharing shares in Nextcloud's shape over ShareService; public links first; label/note/hide-download in a layer table.
* [Share rights](nc-share-rights.md) - A share with a person or group keeps Nextcloud's permission bits, and the engine goes by them.
* [Federated sharing - measured, built in four steps](nc-federation.md) - OCM discovery (built), incoming and outgoing shares.
* [Fork releases are tagged v<upstream>-nc.<n>](release-tags.md) - e.g. v0.11.0-nc.1, created on main as a GitHub release; approved by the person.
* [Calendar objects keep the VCALENDAR header their client sent](nc-calendar-headers.md) - header lines stored per object and restored on GET/REPORT on the Nextcloud DAV front.
* [File versions are kept by a trigger and counted as blob references](nc-file-versions.md) - /remote.php/dav/versions/ over inplace.nc_file_versions; the old content becomes a version in the overwrite's transaction; the reference registry counts the table.
* [X-OC-Mtime follows Nextcloud's lower bound on the Nextcloud surface](nc-client-mtime.md) - mtimes after 1970-01-02, integer or decimal, accepted on /remote.php/dav; upstream's 2000 floor stays on REST.
* [Dates in the future are kept on the Nextcloud surface](nc-client-mtime-future.md) - a file from a computer whose clock was wrong syncs, as on Nextcloud.
* [System tags live in the layer's own tables, measured against the reference](nc-system-tags.md) - /remote.php/dav/systemtags and systemtags-relations; assignments cascade with their file or folder; admin-only edits.
* [Rules that tag files, as Nextcloud's automated tagging](nc-flow.md) - files_automatedtagging and the nine conditions of workflowengine, run from a queue the file tables fill.
* [Rules that run a command, also in an image without a shell](nc-flow-scripts.md) - workflow_script; off until the operator allows it, without the server's environment.
* [File reminders end in an Enoiko notification that Nextcloud clients read too](nc-file-reminders.md) - The files_reminders API, how due reminders are sent, and the Nextcloud notification list.
* [Reminders are set in Enoiko's web interface as in Nextcloud's](nc-reminders-web.md) - "Set reminder" with Nextcloud's presets, on the same table as the apps.
* [Nextcloud's links to files lead to Enoiko's pages](nc-file-links.md) - /f/<file id> as a page, /apps/files/… redirected to it.
* [The app menu, the app lists and the apps' own addresses](nc-apps.md) - core/navigation, cloud/apps, core/autocomplete, app pictures; /apps/calendar and the like lead to Enoiko's pages.
* [A subscribed web calendar is an Enoiko calendar the server keeps up to date](nc-calendar-subscriptions.md) - Creating calendars and webcal subscriptions over DAV; feeds are fetched from public addresses only.
* [Shared calendars and address books keep their Nextcloud address](nc-shared-collections.md) - `<uri>_shared_by_<owner>` in the recipient's home, with their own name and colour; removing one hides it for them only.
* [Order, visibility, transparency and time zone of a calendar are kept](nc-calendar-settings.md) - stored per account, also on calendars shared with it.
* [Private events stay private in shared calendars](nc-event-privacy.md) - hidden from recipients and visitors; readers see confidential ones as "Busy".
* [The server tells the other people of an event](nc-invitations.md) - invitations, answers, cancellations, free and busy times.
* [Calendars are published by link, and exported as one file](nc-public-calendars.md) - public-calendars, the page at the old address, `?export`.
* [Calendar programs find people and groups by name](nc-principal-search.md) - principal-property-search, with the share sheet's search.
* [Clients are answered in the account's language](nc-language.md) - activities, notifications, the dashboard and the names of its own collections are worded as Nextcloud words them.
* [The OCS API answers in XML unless JSON is asked for](nc-ocs-xml.md) - for scripts and older libraries; unknown addresses answer 998.
* [Incoming shares are mounted into the recipient's Nextcloud tree](nc-share-mounts.md) - per-recipient target paths (inplace.nc_share_targets); requests below a mount run against the owner's folder; DELETE of the mount root never reaches the owner's data.
* [Accounts that had TOTP in Nextcloud keep a second factor](nc-totp.md) - native TOTP for password accounts: login second step, enrolment, backup codes; the importer keeps the secrets; app passwords and OIDC unaffected.
* [Nextcloud OAuth2 clients keep working against the fork](nc-oauth2.md) - authorize and token endpoints of the oauth2 app, measured on the reference; every grant is backed by an Enoiko app password.
* [Administrators can impersonate an account](nc-impersonate.md) - Nextcloud's impersonate app: switch from the users table and back, its refusals and messages kept; audit lines for every attempt.
* [What one request may cost, and what the layer checks beside its caller](layer-limits.md) - limits on the work a small request can cause, and acting for someone else.
* [Accounts are told about sign-ins from unusual networks](nc-suspicious-login.md) - Nextcloud's suspicious_login: a rule over sixty days of sign-in history in place of its model; notification, mail and throttling as measured.
* [Files can be sent to Paperless-ngx](nc-paperless.md) - Nextcloud's integration_paperless: its two OCS calls as measured, a settings card and a file menu entry; local addresses only when the operator allows them.
* ["Import contacts" from a vCard file](nc-contacts-import.md) - the Contacts app's import call as measured, advertised through client_integration for the desktop client's file menu.
* [Sharing fills "Recently contacted"](nc-contacts-interaction.md) - share recipients become cards in the sharer's Recently contacted book.
* [Calendar objects and cards keep the name the client gave them](nc-dav-object-names.md) - no lost or doubled objects for clients that name them themselves.
* [The server reports Nextcloud 35.0.4 and its default colour](nc-version.md) - what the apps enable features by, and the colour they tint themselves with.
* [Avatars answer at Nextcloud's other addresses](nc-avatar-addresses.md) - /avatar/<user>/<size> and the dark variants.
* [App passwords may create shares and public links, as on Nextcloud](nc-app-password-sharing.md) - Nextcloud pairings carry sharing:rw; hand-made app passwords keep sharing:ro.
* [Activity app, recorded from the file tables](nc-activity.md) - the activity API, filled from triggers on the file tables and fanned out per user.
* [Dashboard API with the widgets the layer can fill](nc-dashboard.md) - activity, favourite files and recent statuses widgets; layout and statuses.
* [Recommended files are what was changed or commented on last](nc-recommendations.md) - the recommendations app's list and its dashboard widget.
* [File locks like Nextcloud's files_lock](nc-files-lock.md) - user locks over WebDAV and OCS, nc:lock properties, 423 for everyone but the owner.
* [File properties the clients ask for are answered as Nextcloud does](nc-asked-props.md) - lock types, reminder dates, share attributes.
* [A folder's Readme.md stands above its listing](nc-rich-workspace.md) - nc:rich-workspace and the workspace calls of the Text app.
* [The apps find a logo where the capabilities say](nc-theming-logo.md) - account header logo in the apps.
* [The instance's own name, colours and logo reach the apps](nc-theming.md) - Nextcloud's theming settings, set on the appearance page and answered in the capabilities.
* [Download limits of public links over files_downloadlimit](nc-download-limit.md) - Nextcloud's download-limit API over Enoiko's per-link cap.
* [Recipients share on, and links take uploads, beside upstream's roles](nc-resharing-and-link-uploads.md) - The share bit and link rights in the layer, the one gate for both, and public.php/dav.
* [Shares by mail as upstream links that remember their recipient](nc-share-by-mail.md) - sharebymail (shareType 4) over Enoiko's links.
* [The share sheet's recipient search answers like Nextcloud's](nc-sharees.md) - sharees with Nextcloud uids, display names, groups and addresses.
* [Comments on files in the layer, as Nextcloud's comments app](nc-comments.md) - /remote.php/dav/comments, oc:comments-* props, mention notifications.
* [Online status in the layer, as Nextcloud's user_status app](nc-user-status.md) - heartbeat, status, messages, others' status.
* [Provisioning API in the layer, with the login password for administrators](nc-provisioning.md) - cloud/users and cloud/groups, and the password door.
* [An account's profile, with who sees each part of it](nc-profile.md) - Profile fields, the page `/u/<uid>` and the card at a name; what visitors see, and how to switch it off.
* [Push notifications to the official apps through their push proxy](nc-push.md) - device registration and encrypted delivery as the notifications app does it.
* [Password policy capability and calls, advertising only what Enoiko enforces](nc-password-policy.md) - generate and validate for link passwords.
