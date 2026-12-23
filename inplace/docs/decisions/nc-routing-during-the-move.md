---
type: Decision
title: While accounts move one by one, Enoiko stands in front and passes the rest to Nextcloud
description: Proposal, not built - how moved accounts reach Enoiko and the others Nextcloud under one host name, compared with a map in the reverse proxy, a second host name, and one switch for all.
tags: [importer, migration, routing]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-22T22:30:00Z" }
---

# Context

[Accounts move one at a time](importer-runs-per-account.md), and clients must
not notice. So for a while two servers share one host name, and each request
has to reach the one that has the account.

What a request says about its account:

| Request | Names the account by |
|---|---|
| Sync clients, CalDAV, CardDAV, notes | Basic auth user name, and mostly the uid in the path |
| OAuth2 clients | an opaque token |
| Browser | a session cookie |
| Public links | the link's token |
| Sign-in page, SSO callback, new device | nothing yet |

One danger decides more than convenience: **a change that reaches Nextcloud
after the import has read the account is lost.**

# Options

1. **Enoiko in front.** It knows who is here (`inplace.nc_imports`), who is
   not (`inplace.nc_accounts`), its tokens, sessions and links. What is not
   its own it passes on to Nextcloud unchanged.
2. **A map in the reverse proxy**, written from `enoiko nextcloud status`. No
   new code in Enoiko. But a proxy sees only the Basic auth name; tokens,
   cookies and links need a workaround each. Every proxy is configured
   differently, and each account needs a reload at the right moment.
3. **A second host name for Enoiko** until all have moved. Simple and safe,
   but every device has to be set up again, some twice.
4. **No split: one switch for all.** What the
   [playbook](../playbooks/import-from-nextcloud.md) does now. Accounts are
   imported and tried out beforehand, one by one; at the switch only what
   changed is read again.

# Proposal

**Option 4 stays the recommended way**, because nothing between accounts
breaks: shares between somebody here and somebody there cannot work in any
split. **Option 1 is what to build** for moves that must take days.

Enoiko would decide in this order and stop at the first answer:

1. Basic auth name, or else the uid in the path: moved → here; in
   `nc_accounts` and not moved → Nextcloud.
2. A token, session or link Enoiko issued or imported → here. A session
   cookie of Nextcloud, or a token or link Enoiko does not know → Nextcloud.
3. An SSO callback whose `state` Enoiko did not issue → Nextcloud, which has
   [the same callback address](nc-oidc-sign-in.md).
4. No hint → Enoiko's sign-in page. Whoever signs in there and has not moved
   is sent on to Nextcloud's, and a cookie remembers it.

**While an account is being imported neither server gets its requests.**
Enoiko answers 503, as Nextcloud does in maintenance mode, and the import
starts reading only after the last request passed on for that account has
ended. That closes the gap named above, and only something that sees every
request can do it.

It would be off unless an address for Nextcloud is configured, and passes on
only to that address. Nextcloud must see the client's address
(`trusted_proxies`), or its brute-force protection locks everybody out
together.

# To find out before building

* How sync clients take a 503 for one account, and for how long.
* Connecting a new device: the flow starts before anybody has a name. Either
  Enoiko starts Nextcloud's flow behind its own, or people wait with new
  devices until they have moved.
* Uploads in chunks that began before the import: they must fail in a way
  that makes the client start over.
