---
type: Decision
title: The instance's own name, colours and logo reach the apps
description: Nextcloud's theming settings, set on the appearance page and answered in the capabilities.
tags: [compatibility, clients, theming]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T09:40:00Z" }
---

# Context

Nextcloud's apps show the name, colours and logo of the server they are
connected to. They read them from `theming` in the capabilities, which the
administrator sets in Nextcloud's theming app. Here the answer was always the
default ([logo](nc-theming-logo.md)).

Measured on the reference (35.0.4) with `occ theming:config`:

| set | changes in the capabilities |
|---|---|
| `name`, `slogan`, `url`, `imprintUrl`, `privacyUrl` | the key of that name; tags are taken out of the name |
| `primary_color` | `color`, `primaryColor`, `defaultPrimaryColor`; `color-text` is black below a contrast of 4.5 with white, `inverted` follows it; `color-element…` as below |
| `background_color` | `background`, `backgroundColor`, `defaultBackgroundColor`, `background-text`, `background-plain` |
| `logo` | `logo`, `logoheader` and `favicon` name `/apps/theming/image/logo?useSvg=1&v=<n>` |
| `background` | `background` names `/apps/theming/image/background?v=<n>`, `background-default` is false |

The colour of elements moves the lightness (HSL) by 0.3 where it is below 0.2,
and on a bright background also where it is above 0.8. Pictures are served
without a sign-in.

# Decision

* The settings, a logo and a background are kept in the layer
  (`inplace.nc_theming…`, `src/inplace/theming.rs`) and laid over the
  capabilities. A change is seen by every process within five seconds, and
  `v` rises with it.
* They are set by an administrator on Enoiko's appearance page, or with
  `/api/admin/nextcloud/theming`. A change is in the audit log.
* The importer takes them over from `appconfig` and
  `appdata_…/theming/global/images/`, with the first account and only while
  nothing was ever set here: a later run must not undo what an administrator
  changed. What Enoiko refuses (an address that is none, a picture over 5 MB)
  is named in the output, and the rest comes over.
* Enoiko's own pages follow upstream's themes, not these settings.
* `status.php` keeps the product name
  ([decision](nc-productname.md)): clients know the server by it.

# Differences from Nextcloud

* Addresses must be web addresses; the reference takes any text.
* Texts are answered as entered. The reference escapes them for HTML
  (`&amp;`).
* Without a background colour the background has the primary colour.
  Nextcloud shows its default photo there, which Enoiko does not have.
* The separate pictures for header and favicon are not kept: with a logo set,
  the reference's capabilities do not name them.
* A colour or picture per account (`disable-user-theming`) belongs to
  Nextcloud's web interface and has no counterpart.
