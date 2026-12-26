---
type: Reference
title: "Gap analysis: Nextcloud's apps, the move and the photos"
description: What the analysis of December 2026 found missing, and for each point whether it is done, open or left out on purpose.
tags: [compatibility, roadmap]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T14:00:00Z" }
---

The analysis compared a trimmed-down Nextcloud 35.0.4 with Enoiko before the
layer existed. This page says where each point stands. "Done" means done and
measured against the reference where clients can see it; the decision has the
differences that stay.

# Done

| Nextcloud | where |
|---|---|
| Upper case in account names | [decision](../decisions/case-preserving-nc-uid.md) |
| Calendars, tasks and contacts below `/remote.php/dav` | [paths](../decisions/nc-dav-front.md), [subscriptions](../decisions/nc-calendar-subscriptions.md), [settings](../decisions/nc-calendar-settings.md), [shared ones](../decisions/nc-shared-collections.md), [private events](../decisions/nc-event-privacy.md), [published ones and `?export`](../decisions/nc-public-calendars.md), [search for people](../decisions/nc-principal-search.md), [import](../decisions/nc-contacts-import.md), [recently contacted](../decisions/nc-contacts-interaction.md) |
| `files_sharing`, `sharebymail`, `files_downloadlimit` | [share API](../decisions/nc-share-api.md), [shares in the tree](../decisions/nc-share-mounts.md), [what a share allows](../decisions/nc-share-rights.md), [resharing and upload links](../decisions/nc-resharing-and-link-uploads.md), [by mail](../decisions/nc-share-by-mail.md), [download limit](../decisions/nc-download-limit.md), [recipient search](../decisions/nc-sharees.md) |
| `federatedfilesharing` | [sharing between servers](../decisions/nc-federation.md) in both directions; sharing on is [open](#open) |
| `notifications`, push | [list and reminders](../decisions/nc-file-reminders.md), [push](../decisions/nc-push.md) |
| `provisioning_api` | [decision](../decisions/nc-provisioning.md) |
| `password_policy`, `suspicious_login`, `bruteforcesettings` | [policy](../decisions/nc-password-policy.md), [sign-ins](../decisions/nc-suspicious-login.md); upstream limits failed sign-ins itself |
| `notes`, `text` | [notes](../decisions/nc-notes-api.md), [editing from the apps](../decisions/nc-direct-editing.md), [folder descriptions](../decisions/nc-rich-workspace.md); editing together in the web page is upstream's |
| `files_trashbin` | [deleted folders](../decisions/nc-trash-bin.md) |
| `files_versions` | [decision](../decisions/nc-file-versions.md) |
| `twofactor_totp`, `twofactor_backupcodes`, `oauth2`, `user_oidc` | [TOTP](../decisions/nc-totp.md), [OAuth2](../decisions/nc-oauth2.md), [OIDC](../decisions/nc-oidc-sign-in.md) |
| `activity`, `comments`, `user_status` | [activity](../decisions/nc-activity.md), [comments](../decisions/nc-comments.md), [status](../decisions/nc-user-status.md) |
| `files_lock`, `files_reminders` | [locks](../decisions/nc-files-lock.md), [reminders](../decisions/nc-reminders-web.md) |
| `systemtags`, `files_automatedtagging`, `workflowengine`, `workflow_script` | [tags](../decisions/nc-system-tags.md), [rules](../decisions/nc-flow.md), [commands](../decisions/nc-flow-scripts.md) |
| `dashboard`, `recommendations` | [dashboard](../decisions/nc-dashboard.md), [recommended files](../decisions/nc-recommendations.md) |
| `profile`, `theming`, the app menu | [profile](../decisions/nc-profile.md), [theming](../decisions/nc-theming.md), [menu and old addresses](../decisions/nc-apps.md) |
| `impersonate`, `integration_paperless` | [impersonate](../decisions/nc-impersonate.md), [Paperless](../decisions/nc-paperless.md) |
| `previewgenerator`, `photos` | [previews](../decisions/nc-previews.md), [albums](../decisions/nc-photo-albums.md) |
| Everything the move has to bring | [playbook](../playbooks/import-from-nextcloud.md), with a dry run, repeated runs and a rehearsal |
| What Immich was used for: faces, places, albums, search by meaning, live photos, archive, this day in earlier years | [catalogue](../decisions/photo-ml-in-rust.md), [photo page](../decisions/photo-library.md) |

# Open

| point | state |
|---|---|
| Invitations: the server tells the other people of an event about it, by mail and in their calendars | Done ([decision](../decisions/nc-invitations.md)), also for events changed on Enoiko's own calendar page |
| Searching a calendar by UID or text (`calendar-query`) | Done; the whole calendar was answered |
| Notes on shares with people and groups, and `nc:note` for those who got them | Done ([decision](../decisions/nc-share-api.md)); they were dropped |
| Tags that only some groups may assign | Done ([decision](../decisions/nc-system-tags.md)) |
| File requests: upload links where guests give a name | Done ([decision](../decisions/nc-resharing-and-link-uploads.md)) |
| Sharing on what another server shared | in work, last step of federation |
| Pictures in HEIC and AVIF | waits for a decision ([draft](../decisions/heic-and-avif.md)); until then they have no preview and are not in the catalogue |
| Trial run with unchanged clients on real devices | needs the devices ([how to](../playbooks/trial-run-with-devices.md); [roadmap](roadmap.md), item 4) |

# Left out on purpose

| Nextcloud | why |
|---|---|
| `appstore`, `updatenotification`, `firstrunwizard` | they look after a Nextcloud |
| `logreader`, `serverinfo` | pages for administrators; Enoiko has its own log view and `/metrics` |
| `privacy`, `related_resources`, `weather_status`, `lookup_server_connector` | parts of Nextcloud's web pages, or calls to Nextcloud's own services |
| `files_checksum` | shows checksums in Nextcloud's file view; no client asks for it |
| Templates, folder tree, link previews, translation and AI calls | asked by Nextcloud's web page only |
| An import from Immich | not wanted: the photos are catalogued where they are |
| Converting videos for playback | too heavy for a small machine; videos play as they are |
| Data without a place in Enoiko | [what the importer leaves behind](../decisions/importer-leaves-behind.md) |
