---
type: Decision
title: Files can be sent to Paperless-ngx, like Nextcloud's integration_paperless
description: Nextcloud's two OCS calls as measured, a settings card and a file menu entry; local addresses only when the operator allows them.
tags: [compatibility, security]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-23T01:05:00Z" }
---

# Context

The instance being replaced runs `integration_paperless` (1.0.14): each
account enters its Paperless-ngx address and API token under "Connected
accounts", and the Files app offers "Send to Paperless" for a file once
both are set. Measured on the reference (`test_paperless.py`, both
targets, against a fake Paperless):

* `PUT /ocs/v2.php/apps/integration_paperless/config` with `url` and
  `token`: 200, `data: null`; one of them missing: 400, empty body.
* `POST …/upload/{fileId}`: the file goes to
  `<url>/api/documents/post_document/` as multipart `document` (file name,
  MIME type) and `title` (file name), with `Authorization: Token <token>`;
  200, `data: null`. No configuration, an unknown id, a folder, or
  Paperless refusing: 500, `data: null`.
* Nextcloud's HTTP client reaches no address on the server's own network
  unless `allow_local_remote_servers` is set; the upload then fails like
  any other.

# Decision

* Both OCS calls (v1 and v2) as measured, `files` scope read-only; the
  file is read with the caller's permissions, so nothing they cannot read
  leaves the server. Redirects are not followed.
* Address and token per account in `inplace.nc_paperless` (layer schema
  step 24), the token in plain text as Nextcloud keeps it in the
  preferences, so the importer can carry it over.
* Local addresses only with `ENOIKO_NEXTCLOUD_ALLOW_LOCAL_REMOTE_SERVERS=true`
  (Nextcloud's switch under its own name). Paperless usually runs on the
  own network, so an operator whose users use it sets this, as they had to
  on Nextcloud. Names are resolved by the public-only resolver of
  `outbound.rs`, so a name cannot be pointed inside afterwards.
* Web client: a "Paperless" card on the authentication page (address,
  token; the token is never sent back, an empty field keeps it), and
  "Send to Paperless" in the files context menu for files, once both are
  set. Web API `GET`/`PUT /api/auth/nextcloud/paperless` and
  `POST /api/auth/nextcloud/paperless/send/{file_id}`.

# Consequences

* The importer should copy the `integration_paperless` `url` and `token`
  preferences into `inplace.nc_paperless` (`paperless::store`).
