---
type: Decision
title: Nextcloud's app config is a store, read by the settings the layer acts on
description: Administrator settings by Nextcloud's app ids and keys in inplace.nc_appconfig, changed through provisioning_api's config endpoints; the layer reads the keys it acts on.
tags: [compatibility, sharing, administration]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-23T14:40:00Z" }
---

# Context

A Nextcloud administrator sets server behaviour in the app config:
`core` / `shareapi_default_internal_expire_date`, `shareapi_enforce_links_password`
and many more. Scripts and Nextcloud's own integration suites change them
through `ocs/v{1,2}.php/apps/provisioning_api/api/v1/config/apps/{app}/{key}`.
Enoiko had no such store: the settings of a migrated server were lost and
every rule that depends on one acted as the default.

# Decision

* `inplace.nc_appconfig (appid, configkey, configvalue)` (layer schema
  step 33) keeps settings as strings, by Nextcloud's own ids and keys, as
  `oc_appconfig` does. Nextcloud's value types and lazy flag are not kept:
  every reader parses its key the way Nextcloud does (`yes` is on).
* Nextcloud's endpoints answer as the reference does (measured): list apps,
  list an app's keys, read a value with `defaultValue`, set, delete. The
  keys Nextcloud refuses (`enabled`, `installed_version`, `types`,
  `core` / `public_*`, `remote_*`, `encryption_enabled` other than `yes`)
  are refused the same way. Reading needs an administrator; changing needs
  the administrator's login password (the provisioning door, decision
  `nc-provisioning.md`), as Nextcloud asks for password confirmation.
* A key that was never set has no row; deleting a key removes the row and
  the reader's default applies again.
* `app_config::ACTED_ON` lists the keys the layer reads. The importer takes
  over exactly those, once, with the first account
  ([import](importer-shares-last.md)), so nothing looks in force that is not; a unit test
  checks that the share code reads no key missing from the list.
* First readers: the expiry of new shares (`shares::new_expiry`), Nextcloud's
  share manager rules for user and group shares and for links: a default
  expiry, an empty `expireDate` asking for none, an enforced maximum.

* Second readers (`src/inplace/share_rules.rs`): who may share
  (`shareapi_exclude_groups` with its list, `yes` or `allow`) and whom the
  share sheet offers and a share may go to (enumeration on or off,
  restricted to groups, the full-match switches,
  `shareapi_only_share_with_group_members` with its exception list,
  `shareapi_allow_group_sharing`). The share sheet answers nobody for a
  user who may not share; a refused share is 403 with Nextcloud's words
  and an `nc_share.rejected` audit line. Upstream's group of all internal
  accounts never counts as a shared group. The phone-book restriction
  lists nobody, since no phone book is kept.

* Links and shares by mail need a password when
  `shareapi_enforce_links_password` is on, and keep it. The capabilities'
  sharing block (password, expiry, group sharing) is filled in from the
  settings on each answer (`capabilities::configured`).

* Four sharing switches are typed booleans on Nextcloud 35
  (`shareapi_default_expire_date`, `shareapi_enforce_expire_date`,
  `shareapi_enforce_links_password`, `shareapi_enable_link_password_by_default`):
  a value being set is read as on/off ("yes", "true", "on", "1" …) and
  stored as "1" or "0"; anything else fails with 500. Reading one also
  takes "yes". Every other key keeps its text, and only "yes" is on.

# Consequences

Settings that exist as environment variables (the federation switches)
stay there for now; moving one into the app config means the variable
becomes its default. Pinned by `test_app_config.py`,
`test_share_expiry.py` and `test_sharee_rules.py`, all passing against
the reference.
