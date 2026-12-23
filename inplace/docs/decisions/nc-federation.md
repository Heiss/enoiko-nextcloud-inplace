---
type: Decision
title: Federated sharing - plan, not yet built
description: What federatedfilesharing and OCM need here, measured against the reference, and in what order.
tags: [compatibility, sharing, federation, plan]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-23T05:30:00Z" }
---

# Context

Measured on the 35.0.4 reference (federatedfilesharing,
cloud_federation_api):

* `/ocm-provider/` and `/.well-known/ocm` answer OCM discovery
  (`apiVersion` `1.0-proposal1`, `version` `1.1.2`, `endPoint` `/ocm`, a
  public key for signed requests, resource type `file` with protocol
  `webdav`).
* Capabilities: `files_sharing.federation` `outgoing`/`incoming` true,
  expiry supported.
* The sharee search answers a `remotes` entry (shareType 6,
  `user@server`) for any search with an `@`; an e-mail entry beside it.
* `POST .../shares` with shareType 6 sends the share to the other
  server's `/ocm/shares`. The recipient accepts it from a notification
  and the share is mounted from the sender over WebDAV
  (`/public.php/webdav` with the share token as user).

Enoiko today answers consistently that there is none: capabilities say
`incoming`/`outgoing` false, so the apps do not offer it; discovery is
404; the sharee search has no `remotes`. Nothing is broken; the feature
is absent.

# Decision (plan)

Built in this order, each step on both targets in nc-compat, each behind
the capability turning true only at the end:

1. **Discovery and identity**: `/.well-known/ocm`, `/ocm-provider/`, a
   server key pair (RFC 9421 signatures, as Nextcloud 30+ signs), cloud
   IDs `uid@host` in the profile and the sharee search.
2. **Incoming**: `POST /ocm/shares` (signed), a pending share with a
   notification, accept/decline (`/ocs/v2.php/apps/files_sharing/api/v1/remote_shares`),
   and the remote folder mounted read-through over WebDAV. This reuses
   the mount machinery of share mounts, with a remote backend. Outbound
   calls go through `src/inplace/outbound.rs` (public addresses only).
3. **Outgoing**: shareType 6 creates a link-like grant with its own
   token, sent to the remote `/ocm/shares`; `public.php/webdav` must be
   served for the token (shared with the link-upload work of the photo
   thread, decision `nc-resharing-and-link-uploads.md`).
4. **Lifecycle**: unshare, permission change and decline notifications
   both ways (`/ocm/notifications`), reshares of remote shares.

Security: incoming requests are accepted only when signed by the key the
sender's discovery publishes; the trusted-servers list (`federation` app)
is not needed for that. Remote mounts are fetched only from public
addresses, like the push proxy.

The importer moves existing federated shares only after step 3; until
then they are reported as not moved.
