---
type: Reference
title: Results of Nextcloud's own test suites
description: How many scenarios of Nextcloud's Behat suites pass against Enoiko, and what the others need.
tags: [compatibility, testing]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T15:00:00Z" }
sources:
  - id: harness
    resource: ../../tests/nc-behat/run.sh
    title: The harness
---

Nextcloud 35.0.4's integration suites, run against Enoiko with
[`inplace/tests/nc-behat/run.sh`](../playbooks/run-compat-suite.md).[^harness]
The numbers are a map, not a score: a scenario fails as a whole when one of
its steps needs `occ` or a page that Enoiko does not have.

| suite | pass | scenarios |
|---|---|---|
| `default` | 37 | 155 |
| `comments` | 11 | 11 |
| `dav` | 82 | 119 |
| `files` | 64 | 147 |
| `files_reminders` | 3 | 3 |
| `capabilities` | 1 | 12 |
| `collaboration` | 1 | 14 |
| `sharees` | 5 | 85 |
| `sharing` | 83 | 169 |
| `filesdrop` | 18 | 21 |
| `routing` | 0 | 3 |
| `theming` | 0 | 9 |

# What the rest needs

**Will not pass, on purpose.** These test Nextcloud's own machinery.

* `occ` commands that have no counterpart, such as `files:transfer-ownership`
  or `files:scan`, and a look into the data directory or a local external
  storage.
* Nextcloud's web login (`/index.php/login`) and its session cookies. Enoiko
  has its own pages ([clients sign in](../decisions/index.md) with app
  passwords and the login flow).
* Apps being switched on and off, and routes of the `testing` app.
* Accounts, groups and names that Enoiko does not take: user ids with `@`,
  groups with accents or a separate display name, sub-administrators.
* PROPFIND answers that hold *only* what was asked for. Enoiko adds
  properties, which clients ignore
  ([decision](../decisions/nc-asked-props.md)); three checksum scenarios
  look at the first property of the answer.

**Open**, see the [gap analysis](gap-analysis.md):

* server settings of the sharing API (default expiry, enforced passwords,
  who may share with whom), which the scenarios set through the `testing` app;
* download restrictions of shares;
* generated avatars for guests, enforced two-factor sign-in.

[^harness]: `inplace/tests/nc-behat/`: `run.sh`, the proxy `door.py`, and
    `suites.txt` with the suites that make sense here.
