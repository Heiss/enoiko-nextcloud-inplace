---
type: Decision
title: Nextcloud OAuth2 clients keep working against the fork
description: The oauth2 app's endpoints (authorize, token) and Bearer access on the Nextcloud surface, measured on the reference; each grant is backed by an Enoiko app password.
tags: [auth, compatibility, importer]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-22T09:10:00Z" }
---

# Context

Nextcloud's bundled `oauth2` app lets an admin register clients. Third-party
integrations use it, for example document servers, automation tools and
some mobile apps. Peter asked for OAuth2 clients to keep working after the
move. Upstream Enoiko is an OIDC *client* only. It has no authorization
server of its own.

# Measured on the reference (35.0.4)

| request | answer |
|---|---|
| `occ oauth2:add-client <name> <redirect>` | client id and secret, 64 characters each |
| `GET /apps/oauth2/authorize?response_type=code&client_id&redirect_uri&state` (signed in) | `303` to `/login/flow?clientIdentifier=…`, the login flow page with a grant button |
| `POST /login/flow` (grant) | `303` to the **registered** redirect URI `?state=…&code=…` (128 characters) |
| `redirect_uri` other than the registered one | ignored. The registered URI is used, and no error is returned |
| `response_type=token` | redirect with `error=unsupported_response_type&state` |
| unknown `client_id` | `500` |
| `POST /apps/oauth2/api/v1/token` `grant_type=authorization_code` | `{"access_token" (72), "token_type":"Bearer", "expires_in":3600, "refresh_token" (128), "user_id"}` |
| client credentials | form fields `client_id`/`client_secret`, or HTTP Basic; a wrong secret → `400 {"error":"invalid_client"}` |
| code used twice | `400 {"error":"invalid_request"}` |
| `grant_type=refresh_token` | new access **and** refresh token; the old access token is `401` at once, and the old refresh token is `400 invalid_request` |
| `Authorization: Bearer <access>` on WebDAV and OCS | works like an app password |

# Decision (proposed)

* **Layer tables**: `inplace.nc_oauth_clients` (name, redirect URI,
  client id, secret hash), `inplace.nc_oauth_codes` (hashed, single use,
  10 minutes) and `inplace.nc_oauth_grants` (per user and client: hashed
  access and refresh tokens, expiry, and the app password backing it).
* **Every grant is an Enoiko app password.** The access token is the
  plaintext of a freshly minted app password, labelled with the client's
  name, with the same scope ceiling as any app password. A refresh mints
  the next one and deletes the old one, so the old access token stops
  working at once, as on the reference. Bearer requests on the Nextcloud
  surface go through the same verification, lockout and audit path as
  Basic requests with an app password. That needs one seam in the Basic
  auth middleware: it accepts `Bearer` after checking the token's expiry
  in the grant table. The user sees each client in their app password list
  and can revoke it there.
* **Authorize** reuses the pairing page that Nextcloud's login flow v2
  already has in the SPA (`/nextcloud/grant`), as a new pending-flow kind.
  The user signs in, with TOTP if enrolled, and grants. The redirect goes
  to the registered URI, never to a provided one.
* **Token endpoint** `POST /apps/oauth2/api/v1/token`, in the layer,
  with the reference's error bodies.
* **Clients** are managed by admins: a page in the SPA's admin section and
  an `enoiko nextcloud oauth2` CLI matching `occ oauth2:*`. The importer
  takes clients over with their ids and secrets (Nextcloud stores the
  secret encrypted, and the importer can decrypt it with the instance
  secret). Grants are not taken over: an access token lives for an hour,
  and clients re-authorize once.

# Alternatives

* **Map OAuth2 onto Enoiko's own sessions.** Sessions are web sessions
  with DPoP and CSRF rules made for a browser. Clients would need special
  cases everywhere, and the token would be invisible in the app password
  list.
* **Import grants as well.** Nextcloud's refresh tokens are hashed, so they
  could be checked but not re-issued under the same value. Since one
  re-authorization per client is the only cost, simpler is better.

# Order of work

1. Tables, token endpoint and Bearer seam, with clients made by the CLI.
   Pinned against the reference with a client made by `occ`.
2. Authorize page in the SPA.
3. Admin page and the importer's part.
