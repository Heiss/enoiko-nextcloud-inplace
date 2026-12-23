---
type: Decision
title: The app menu, the app lists and the apps' own addresses
description: core/navigation, cloud/apps, core/autocomplete, app pictures, and old page addresses that lead to Enoiko's pages.
tags: [compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T08:50:00Z" }
---

# Context

The desktop client fills its "Apps" menu from
`/ocs/v2.php/core/navigation/apps?absolute=true`, administrators' scripts
ask `cloud/apps`, and bookmarks point to `/apps/calendar` or
`/settings/user`. All of it answered 404, and so did a number of pictures
whose addresses the layer itself hands out with activities and
notifications.

# Decision

* **The menu** (`src/inplace/apps.rs`) lists what the server does and the
  operator has switched on: files, photos, calendar, contacts, activity and
  notes, with the reference's ids, order, addresses and names in the
  account's language. The menu behind the picture has the profile, the
  settings and, for administrators, the administration and the accounts.
* **The addresses in it are Nextcloud's** (`/apps/calendar/`), and
  `src/inplace/links.rs` leads each to Enoiko's page, with whatever is below
  it and with or without `/index.php`. So the menu and old bookmarks end in
  the same place.
* **`cloud/apps`** names the apps whose job is done here, all of them
  enabled. They are parts of the server, so none can be enabled or disabled
  this way. The version is the server's.
* **Group administrators** do not exist in Enoiko: `subadmins` answers with
  empty lists.
* **`core/autocomplete`** gives people and groups in one list, as the
  recipient search of the share sheet finds them
  ([decision](nc-sharees.md)).
* **Shares taken out of the tree** are in `deletedshares` and can be put
  back. No share waits for consent (`shares/pending` is empty), as with
  Nextcloud's default setting.
* **Pictures** below `/apps/<app>/img/` are drawn from the same list as
  those below `/core/img/`; a unit test holds every address in the layer's
  code against it.

# Differences from Nextcloud

* No "Log out" and no "Help" in the settings menu: the first needs a token
  of the browser session, the second is a page Enoiko does not have.
* No dashboard and no teams in the menu; `/apps/dashboard` leads to the
  files.
* A share with a person that the person removed is in `deletedshares` too.
  In Nextcloud it is gone; here the owner's share stays
  ([decision](nc-share-mounts.md)), so it can come back.
* An address below `/apps/` leads to its page before the sign-in, which the
  page then asks for. Nextcloud asks first.
* `config/apps` (settings of apps by their database keys) is not served:
  the settings behind the keys do not exist here.
