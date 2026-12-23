---
type: Playbook
title: Run the compatibility suite
description: Compare Enoiko with the recorded Nextcloud 35.0.4 answers, inspect a difference, and re-record the reference.
tags: [testing, compatibility]
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-20T14:00:00Z" }
---

Details are in `inplace/tests/nc-compat/README.md`; the short form:

| Goal | Command |
|---|---|
| Compare Enoiko with Nextcloud | `just inplace nc-compat` |
| One area only | `just inplace nc-compat -k caldav` |
| Re-record after changing a scenario or the reference pin | `just inplace nc-compat-record` |
| Run one of Nextcloud's own Behat suites | `NC_SERVER_DIR=<checkout of nextcloud/server> bash inplace/tests/nc-behat/run.sh dav` ([results](../progress/behat-results.md)) |
| Poke at the reference by hand | `just inplace nc-reference-up` → http://localhost:8095, credentials in `.work/nextcloud.json` |

When a gap closes, pytest reports `XPASS(strict)` and fails: delete the
entry from `known_gaps.toml`, regenerate the
[baseline](../progress/compat-baseline.md) table (`python3 report.py`), and
commit both with the fix.

A failure prints a unified diff between Nextcloud's normalized answer and
Enoiko's. Lines starting with `-` are what Nextcloud sends.
