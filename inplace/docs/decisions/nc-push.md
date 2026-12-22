---
type: Decision
title: Push notifications to the official apps through their push proxy
description: Device registration and delivery to the push proxy as Nextcloud's notifications app does it.
tags: [compatibility, notifications, security]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-22T19:00:00Z" }
---

# Context

The Android and iOS apps register for push after login
(`POST /ocs/v2.php/apps/notifications/api/v2/push`) and, without an
answer, only show notifications when opened. Upstream answered the route
with a stub. Nextcloud does not reach a phone directly: it encrypts each
notification for the device and posts it to the push proxy the app names
(normally Nextcloud's own), which forwards it to Google's or Apple's
service.

Measured on the reference (35.0.4) and read from its notifications app:

* Registration takes `pushTokenHash` (128 hex digits), `devicePublicKey`
  (a 2048-bit PEM key) and `proxyServer` (`https`). Refusals are 400 with
  `message` `INVALID_PUSHTOKEN_HASH`, `INVALID_DEVICE_KEY`,
  `INVALID_PROXY_SERVER`, or `INVALID_SESSION_TOKEN` for a login
  password. A new registration answers 201, a repeated one 201 as well;
  it is limited to ten per account and hour (429).
* The answer is the account's public key, `deviceIdentifier` (base64
  SHA-512 of `json([cloudId, tokenId])`) and `signature` (RSA-SHA512 of
  that JSON with the account key).
* `DELETE` answers 202 when a registration was removed, else 200.
* Delivery: `POST {proxy}/notifications`, form fields `notifications[n]`,
  each `{deviceIdentifier, pushTokenHash, subject, signature, priority,
  type}`. `subject` is `{nid, app, subject, type, id}` (at most 200 bytes,
  the text shortened with "…"), encrypted with the device key using
  OAEP (`push_encryption_padding` defaults to OAEP: SHA-1 and MGF1-SHA-1);
  `signature` signs the ciphertext with the account key. A notification
  read or deleted is withdrawn with `{nid, delete: true}`, or up to ten
  at a time with `{nids, delete-multiple: true}`, type `background`.
  Devices the proxy reports `unknown` are dropped.

# Decision

* `src/inplace/push.rs` serves `POST` and `DELETE` (a seam points
  upstream's route there). One registration per app password, keyed on
  the app password the request used (Basic, or the one behind an OAuth2
  token), so revoking it removes the device. Declared scopeless, like the
  rest of the notifications API.
* The account key (RSA 2048) is made on first registration and kept
  sealed with the TOTP secret key (`inplace.nc_push_keys`, layer step 20).
* Triggers queue a push when a notification is created for an account
  with devices, and a withdrawal when it is read or deleted unread
  (`inplace.nc_push_queue`); a worker in `start_background` drains the
  queue every two seconds. Delivery is best effort, as on Nextcloud: the
  apps also fetch the list when opened.
* Ten registrations per account and hour, refused ones included, then
  429 with an empty body and an `nc_push.rejected` audit line.
* **Security: the proxy address comes from the phone.** The server posts
  only to public addresses: a literal private address is refused at
  registration (`INVALID_PROXY_SERVER`), and the client resolves names
  through the same public-only resolver as calendar subscriptions
  (`src/inplace/outbound.rs`), without redirects.
  `ENOIKO_NEXTCLOUD_ALLOW_LOCAL_PUSH_PROXY=true` lifts this for a proxy
  on the own network (the suite sets it for its fake proxy on the
  loopback).

# Differences that stay

* The ten-per-hour registration limit is counted per server process, so
  several instances behind one name each allow ten.
* `appType` is stored from the user agent like Nextcloud's, but Talk
  calls (`voip`) do not exist here.
* Web push (`apps/notifications/api/v2/webpush`, the browser's own
  subscription) is not served.
