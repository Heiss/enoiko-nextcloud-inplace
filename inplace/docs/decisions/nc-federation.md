---
type: Decision
title: Federated sharing - measured, built in four steps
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

## Measured on the wire

A capture server stood in for a remote Nextcloud while the reference
shared and was shared with (both test instances in the sandbox):

* **Sending a share**: the reference fetches the peer's
  `/.well-known/ocm` (https unless the cloud id says `http://`), then
  `POST <endPoint>/shares` with `shareWith`, `shareType` `user`, `name`,
  `resourceType` `file`, `providerId` (its share id), `owner`/`sender`/
  `sharedBy` as cloud ids with display names, and
  `protocol.webdav.options.sharedSecret` (the share token) and
  `permissions` `{http://open-cloud-mesh.org/ns}share-permissions`. The
  peer answers 201 `{"recipientDisplayName", "recipientUserId"}`.
* **Signatures**: toward a peer without the `http-sig` capability,
  draft-cavage `rsa-sha512` over `(request-target) content-length date
  digest host`, `Digest: SHA-512=...`, `keyId` `https://<host>/ocm#signature`.
  Toward a peer with `http-sig` it uses RFC 9421 with an ECDSA key. The
  reference verifies an incoming request by fetching the discovery at the
  origin of its `keyId`.
* **Receiving**: a signed share becomes a pending remote share
  (`remote_shares/pending`) with a notification carrying Accept (POST) and
  Decline (DELETE) actions. Accepting sends `SHARE_ACCEPTED` to the
  sender's `/ocm/notifications`, then reads the sender's `status.php` and
  `POST /index.php/apps/files_sharing/shareinfo?t=<token>` before mounting
  `/public.php/webdav` with the token.
* **Unsharing** sends `SHARE_UNSHARED` with the shared secret; a
  permission change sends nothing.
* **Mounting an accepted share** (the stand-in proxied to the
  reference's own public link): on accept the reference reads the root
  over `PROPFIND /public.php/webdav/` (Depth 0, then 1) with Basic
  `<token>:` and fills `file_id`, `mimetype`, `permissions` (31),
  `mtime`, `type`, `item_size` (-1 for a folder) in the `remote_shares`
  row. While the sender is unreachable those stay null and the mountpoint
  answers 404. A taken mountpoint gets ` (2)`.
  Inside the mount, entries carry local file ids, the sender's etags,
  `oc:owner-id` and `oc:owner-display-name` `<uid>@<host>` (no scheme),
  `nc:mount-type` `shared`, `nc:is-mount-root` true only at the root,
  empty `oc:share-types`, `oc:permissions` `SRGDNVCK` on folders and
  `SRGDNVW` on files, share-permissions 31 and 19, size -1 on folders.
  PUT, MKCOL, MOVE inside, GET and DELETE go through to the sender one to
  one, each preceded by PROPFINDs of the target and the root; a MOVE out
  of the mount is a GET there and a DELETE.
* **Switches off** (`files_sharing` `incoming_server2server_share_enabled`
  `no`): discovery is still published; `POST /ocm/shares` is 503 `Server
  does not support federated cloud sharing`, `/ocm/notifications` 501
  `Action "incoming shares disabled!" not supported or implemented.`

# Decision (plan)

Built in this order, each step on both targets in nc-compat, each behind
the capability turning true only at the end:

1. **Discovery and identity** (built, `src/inplace/federation/`):
   `/.well-known/ocm`, `/ocm-provider`, one server key pair (layer schema
   step 27), draft-cavage signing and checking, verified against a request
   the reference sent. Discovery leaves out `http-sig` and
   `exchange-token`, so peers sign with the scheme spoken here. `keyId`
   carries the base URL's own scheme, so a peer reaching an http test
   instance can fetch it. The switches are
   `ENOIKO_NEXTCLOUD_FEDERATION_INCOMING` / `_OUTGOING` (default on, as in
   Nextcloud); switched off, each direction answers as the reference
   does.
2. **Incoming** (built:
   `src/inplace/federation/incoming.rs`, `remote_shares.rs`, layer schema
   step 28): `POST /ocm/shares` checks the signature against the key the
   sender's discovery publishes, that the cloud ids it claims are on the
   host it signed as, and allows five requests per address in twenty
   minutes, all as the reference does, with its messages. A share becomes
   a pending remote share and a notification with Accept and Decline;
   `remote_shares` lists, accepts, declines and leaves, telling the sender
   `SHARE_ACCEPTED` / `SHARE_DECLINED` signed with this server's key; the
   sender's `SHARE_UNSHARED` removes the share. Group shares are refused
   with 501 (the reference fails with a 500).

   **2b, mounting** (built, `src/inplace/federation/mount.rs`): an accepted
   share is a folder in the recipient's files whose requests go to the
   sender's `/public.php/webdav` with Basic `<secret>:`, answered with the
   measured properties above. File ids are local numbers for a v8 UUID
   derived from the share and the path, so they never meet a local file's.
   The root's facts are cached ten seconds and its ETag is folded into
   the ETags of the folders above it, as for share mounts, so sync clients
   notice changes at the sender. Deleting the mount point leaves the share
   (`SHARE_DECLINED`), moving it renames the mount. A file moved across the
   mount's edge is a download and an upload (folders since step 4); LOCK
   and PROPPATCH inside a mount since step 4. Incoming federation
   is on from this step. Outbound calls go through
   `src/inplace/outbound.rs` (public addresses only unless
   `ENOIKO_NEXTCLOUD_ALLOW_LOCAL_REMOTE_SERVERS`, no redirects).
3. **Outgoing** (built, `src/inplace/federation/outgoing.rs`,
   `shareinfo.rs`, layer schema step 29): `shareType=6` makes a link
   (its token is the shared secret, its rights 31 on a folder and 19 on a
   file unless asked otherwise) and offers it to the server the cloud id
   names, at the endpoint that server's discovery publishes, which must be
   on the same host; a server that cannot be found or does not take it
   withdraws the share (403 `Failed to create share.`). Deleting the share
   sends `SHARE_UNSHARED`; the other server's `SHARE_ACCEPTED` is recorded
   and its `SHARE_DECLINED` removes the share, each accepted only from the
   host the share went to, with the token. The sharee search offers a
   typed cloud id under `exact.remotes` (also while switched off, as the
   reference does). `POST /index.php/apps/files_sharing/shareinfo?t=`
   answers from the link's `/public.php/webdav`, so a password, an expiry
   and the visitor rate limit hold; unknown tokens are 404, wrong
   passwords 403, at most 5000 entries. Measured: the reference sends
   nothing on a permission change, and neither does this.
4. **Resharing and moves** (built, `src/inplace/federation/reshare.rs`,
   layer schema step 30). Measured on the reference with signed requests:
   `REQUEST_RESHARE` (`sharedSecret`, `shareWith`, `senderId`) to the
   owner's server answers 201 `{token, providerId}` and the owner's server
   offers the new share itself, with the asking user's cloud id as
   `sharedBy`/`sender` and their display names; the owner lists it only
   with `path` and `reshares=true`, with that cloud id as `uid_owner`;
   it outlives the share it came from; `RESHARE_UNDO` removes it (201
   `[]`), and the owner deleting it sends `SHARE_UNSHARED` to the
   recipient's server and `RESHARE_UNDO` (with the asking server's
   number) to the asking one. Refusals: a missing field is 400
   `RESOURCE_NOT_FOUND` with `validationErrors`, a wrong token 403
   `RESOURCE_NOT_FOUND`, back to the owner or without the share bit 400
   `Internal error at <base>`. The reference also takes a share offer
   whose sender is on another server than the owner (a reshare), and
   an unshare from that sender; here too, but only the owner's server or
   the sender's, and only with the token. The owner's half (a federated
   share whose `shared_by` and `remote_id` are set) is pinned on both
   targets.
   The resharer's half follows Nextcloud's code (`FederatedShareProvider`),
   since the reference in the sandbox cannot mount a share from an http
   server: only the root of a mounted share is reshared through its owner,
   with at most the rights the user holds; the answer is kept in
   `nc_federated_reshares` and listed as the user's share of
   `/<mountpoint>`; deleting it sends `SHARE_UNSHARED` to the recipient's
   server and `RESHARE_UNDO` to the owner's. Stricter than the reference:
   a reshare request or undo is taken only from the server the share went
   to or came from.
   A folder moved or copied across a mount's edge is copied entry by entry
   (at most 10000), and a move deletes the source only once all of it has
   arrived.
   LOCK, UNLOCK and PROPPATCH inside a mount (`mount_props.rs`, layer
   schema step 31), measured between two Nextcloud 35.0.4 servers over
   https: a lock is the recipient server's own (the owner's server never
   hears of it, its owner can still write) and holds against the
   recipient's writes without the token (423); a favorite stays at the
   recipient's server; `lastmodified` goes to the owner's file. Here a
   lock lives in upstream's lock store under a per-mount key, favorites
   in `nc_remote_favorites`, and the rest of a PROPPATCH goes to the
   sender. `/public.php/webdav` takes a PROPPATCH that sets only
   `lastmodified`, from a link that may update; whether the time is then
   applied is up to the owner's own WebDAV, which does not apply it yet.
   Measured as well: the resharer's half between the two servers matches
   what is built (its OCS answer, `SHARE_UNSHARED` to the recipient's
   server and `RESHARE_UNDO` to the owner's when it is taken back); in
   that sandbox Nextcloud's own `RESHARE_UNDO` to another Nextcloud fails
   its RFC 9421 signature check, which does not concern Enoiko, whose
   discovery does not offer `http-sig`.

Security: incoming requests are accepted only when signed by the key the
sender's discovery publishes; the trusted-servers list (`federation` app)
is not needed for that. Remote mounts are fetched only from public
addresses, like the push proxy.

The importer moves existing federated shares
([decision](importer-shares-last.md)).
