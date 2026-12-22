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
| unknown `client_id` | `500` (the fork answers `400`; a server error is not behaviour worth copying) |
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
  in the grant table. The same app password is refused as a Basic
  password once the access token has expired, as Nextcloud expires the
  token itself; an `expires_at` on the app password would let the cleanup
  job delete it, and the grant with it. The user sees each client in their
  app password list
  and can revoke it there.
* **Authorize** redirects to an SPA consent page (`/oauth2/authorize`),
  which is behind sign-in like every protected route, so the user signs
  in first (with TOTP if enrolled) and then grants. Login flow v2's pairing
  page was not reused: its pending-flow state, drive picker and scope
  editor answer questions an OAuth2 client does not ask. The redirect goes
  to the registered URI, never to a provided one.
* **Token endpoint** `POST /apps/oauth2/api/v1/token`, in the layer,
  with the reference's error bodies.
* **Clients** are managed by admins over `/api/admin/nextcloud/oauth2-clients`
  (list, create with the secret shown once, delete, which also revokes the
  app passwords of its grants). The admin card sits in the SPA admin, OIDC tab (`OAuth2ClientsCard.svelte`).
* **Taking over from Nextcloud.** Nextcloud keeps the client secret as
  `HMAC-SHA512(secret)` keyed with `sha512(instance secret . "a")`, and a
  grant's code or refresh token as `sha512(code)`. Both are stored as they
  are (`nc-hmac:` secrets checked against `inplace.nc_instance`; the same
  `hashed_code`), and the grant's app token is already taken over as an app
  password by the importer. So `oauth2::import_client` plus one grant row
  per `oc_oauth2_access_tokens` row lets every client go on refreshing
  without re-authorizing. Users don't notice the move.

  The app password of an imported grant has no deadline of its own: the job
  that deletes expired app passwords would delete the grant with it. Its
  access token runs out through `access_expires_at`. If it already has, the
  row gets a digest no token matches and only holds the grant's place until
  the client refreshes. An authorization nobody picked up stays behind.

# Alternatives

* **Map OAuth2 onto Enoiko's own sessions.** Sessions are web sessions
  with DPoP and CSRF rules made for a browser. Clients would need special
  cases everywhere, and the token would be invisible in the app password
  list.
* **Let clients re-authorize after the move.** Simpler for the importer,
  but every integration would need someone to click through the consent
  again, which is exactly what users should not notice.

# Deviations

* A code presented as a refresh token is refused. Nextcloud accepts it,
  since both are the same column, but no client relies on that.

# Order of work

1. Tables, both endpoints, the Bearer seam, the admin API and the consent
   page. Pinned on both targets by `test_oauth2.py`. Done.
2. The importer's part (`src/inplace/import/oauth.rs`), pinned by
   `inplace/tests/nc-import`. Done.
3. Admin page in the SPA. Done (`OAuth2ClientsCard.svelte`, admin OIDC tab).
