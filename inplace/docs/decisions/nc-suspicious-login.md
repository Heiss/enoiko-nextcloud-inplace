---
type: Decision
title: Accounts are told about sign-ins from unusual networks, like Nextcloud's suspicious_login
description: A rule over sixty days of sign-in history replaces Nextcloud's model; notification, mail and throttling as measured.
tags: [compatibility, security]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-23T00:40:00Z" }
---

# Context

The instance being replaced runs `suspicious_login` (13.0.0 for 35.x).
On every interactive sign-in (not app passwords or tokens) Nextcloud asks
a neural network, trained daily on the last sixty days of sign-ins minus
the most recent seven, whether the address fits the account. When it does
not, the sign-in is recorded and the account gets a notification and a
mail, unless the same address was reported within seven days, more than
ten were reported in two days, or more than three in the last hour.
Without a trained model nothing is judged.

Measured on the reference (the notification created as the app creates
it, then listed over OCS): app `suspicious_login`, object `ip`/the
address, subject "New login detected", the message naming the address,
empty `link` and empty rich lines with `[]` parameters, and one primary
web action "Open iplookup.flagfox.net ↗" to
`https://iplookup.flagfox.net/?ip=<address>`. A request from the reported
address itself is not shown the notification.

# Decision

* Every new token family in `auth.sessions` is queued by a trigger
  (layer schema step 23), so a sign-in through any door is seen without a
  hook in upstream's login code. A background loop judges the queue
  every few seconds.
* Judged: origins `password`, `opaque`, `magic_link`, `oidc`. Every
  sign-in with an address feeds `inplace.nc_login_addresses`; the
  account's sessions (created and last-seen addresses) count as history
  too, so phones and browsers that stay signed in are known.
* The rule in place of the model: suspicious when the address's network
  (IPv4 /16, IPv6 /32) appears in none of the history between sixty and
  seven days ago, and only once such history exists. Networks this wide
  because providers hand out new addresses within their blocks daily.
  The week of not-yet-learnt history and the sixty days are Nextcloud's
  `TrainingDataConfig` defaults.
* Recording and throttling exactly as Nextcloud, with its notification
  states (1 sent, 2 duplicate, 3 two-day peak, 4 one-hour peak) in
  `inplace.nc_suspicious_logins`. Each detection is an audit line
  `suspicious_login.detected` with the state as `reason`.
* The notification and the mail ("New login location detected") use
  Nextcloud's words, except "by an AI model", which would be untrue here;
  "as the AI model did not take any automated actions" becomes "as no
  automated action was taken". The OCS listing hides it from a request
  from the reported address, as Nextcloud does. The notification icon is
  empty, as for the layer's other notifications.
* History older than sixty days is deleted daily.

# Consequences

* Enoiko's own bell (upstream's notification API) shows the warning to
  every session of the account, including one at the reported address;
  only the Nextcloud clients' listing hides it.
* For the first week after the move nothing is judged, as on a fresh
  Nextcloud.
* The nc-compat test drives the path on Enoiko only; the reference cannot
  be given weeks of training data.
