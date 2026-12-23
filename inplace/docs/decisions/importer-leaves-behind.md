---
type: Decision
title: What the importer leaves behind, and why
description: Every table and user setting of a Nextcloud with the supported apps that does not come over, with the reason.
tags: [importer, migration]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T02:55:00Z" }
sources:
  - id: settings
    resource: ../../../src/inplace/import/settings.rs
    title: Settings the importer takes over
---

# Context

"Users notice nothing" needs a list of what they could notice. All tables and
all user preferences of the seeded reference (35.0.4, the supported apps)
were compared with what the importer reads. What a person would miss and
Enoiko has a place for comes over since then: the notes folder, a picture of
one's own, the language, whether hidden files are shown, phones with push
notifications and the key that signs them, files locked by hand, address and token of Paperless, "Recently contacted", and the
settings of calendars ([calendars](nc-calendar-settings.md),
[language](nc-language.md)).

# Decision

The rest stays behind. A line below is the place to look before adding it.

## Noticed, but without a place in Enoiko

| in Nextcloud | what people see | why |
|---|---|---|
| `notifications`, `notifications_webpush` | the list in the apps starts empty | nearly all are about events the activity stream has too; their buttons lead to Nextcloud's own API |
| `preferences` `activity/*`, `notifications_settings` | mails about activities stop | Enoiko sends mails of its own and has one switch for them |
| `appconfig` `theming` `logoheader`, `favicon`, `disable-user-theming` | separate pictures for header and browser tab are gone | the apps are never told of them ([theming](nc-theming.md)) |
| `appconfig` `core` `shareapi_*` not in [`ACTED_ON`](nc-app-config.md) | a rule such as a required password for links is no longer enforced | Enoiko does not act on it yet; stored, it would look as if it did |
| `preferences` `theming/*`, `files/grid_view`, sorting | the web pages start in Enoiko's look | Enoiko keeps look, view and order in the browser |
| `preferences` `photos/photosLocation` | uploads into an album go to `/Photos` | the layer has no other folder for them |
| `reactions` | thumbs under a comment | the clients that show them are Talk and the web page |
| `systemtag_group` | a tag that only some groups may assign can be assigned by admins only | the layer knows no groups on tags; this is the stricter reading |
| `group_admin` | a group's administrator cannot manage it | Enoiko only has administrators of the whole server |
| `calendar_appt_*`, `calendar_proposal_*` | booking pages are gone | pages of the Calendar app |
| `calendar_reminders` | the server announces events of its own accord | the alarms are in the events, which come over; phones and desktop calendars ring by themselves |
| `calendar_invitations` | links in invitations already sent | to be taken over with `scheduling::links::store` |
| `schedulingobjects` | the inbox of invitations | already entered into the calendars |
| `dav_absence`, `calendar_resources*`, `calendar_rooms*` | out-of-office dates, rooms | not in Enoiko |
| `dav_cal_proxy` | managing somebody's calendars as a delegate | share the calendars instead |
| calendars and objects in Nextcloud's trash | cannot be restored | no calendar trash; the report counts them |
| `sharing_*` (empty in 35.0.4), `federated_*` (but `federated_reshares`), `calendars_federated`, `trusted_servers` | shares with groups on other servers, calendars and the list of trusted servers | Enoiko's federation has none of them |
| `circles_*`, `collres_*`, `webauthn`, `user_oidc_id4me`, `storages_credentials` | teams, projects, passkeys, ID4me, external storage | not among the supported apps |

## Nobody misses it

| in Nextcloud | why |
|---|---|
| `bruteforce_attempts`, `ratelimit_entries`, `login_flow_v2`, `known_users`, `privacy_admins`, `authorized_groups`, `user_transfer_owner` | short-lived, or about Nextcloud's own pages |
| `authtoken` of browser sessions, `oauth2` codes | people sign in to the new pages once |
| `file_locks`, `files_lock` of editors, `text_*`, `direct_edit`, `directlink`, `open_local_editor` | held while a file is open |
| `files_lock` with a deadline | Enoiko's locks have none, so it would stay for ever |
| `preview*`, `files_metadata*`, `mimetypes`, `mounts` | Enoiko makes its own from the files |
| `calendarchanges`, `addressbookchanges`, `calendarobjects_props`, `cards_properties`, `notes_meta` | indexes; clients get a new sync token and compare once |
| `jobs`, `job_*`, `migrations`, `activity_mq`, `sec_signatory`, `appconfig` of apps, `webhook_*`, `ex_*`, `*processing_tasks`, `text2image_tasks` | how Nextcloud runs |
| sharing policy, mail server | set once by the administrator in Enoiko (playbook) |

# Consequences

* A browser session does not survive the move: whoever uses the web page
  signs in again.
