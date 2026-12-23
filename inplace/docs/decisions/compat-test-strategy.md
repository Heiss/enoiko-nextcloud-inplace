---
type: Decision
title: Compatibility is tested by comparison with Nextcloud
description: Differential golden answers and litmus scored against the reference; Behat, CalDAVTester and real clients follow as separate work items.
tags: [testing, compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-20T14:00:00Z" }
sources:
  - id: nc-integration
    resource: https://github.com/nextcloud/server/tree/v35.0.4/build/integration
    title: Nextcloud Behat integration suites
  - id: litmus
    resource: https://notroot.de/litmus/
    title: litmus WebDAV test suite
---

# Decision

The question every test answers is "does Enoiko answer like Nextcloud
35.0.4", so the reference instance is part of the test setup, not a
document someone reads.

1. **Differential suite** (`inplace/tests/nc-compat/test_diff.py`). The
   requests the clients send — desktop sync PROPFIND, Android listing,
   chunked upload v2, trashbin, versions, principal discovery, CalDAV and
   CardDAV round trips, Notes API, OCS share and notification APIs — are
   sent to the reference once and their answers, reduced to what a client
   depends on (status, props per status, hrefs, OCS keys and types), are
   committed under `golden/`. Each run sends the same requests to Enoiko
   and compares. CI needs no Nextcloud container.
2. **Every scenario runs twice**: as `bob` and as the mixed-case `Alice`.
   A scenario that passes for one and fails for the other is the
   case-folding blocker and nothing else.
3. **litmus on Nextcloud's paths** (`test_litmus.py`). Upstream already
   runs litmus on `/webdav/`; clients use `/remote.php/dav/files/<uid>/`.
   Nextcloud fails 4 locking tests itself, so the rule is *at least as good
   as the reference*.[^litmus]
4. **Known gaps are strict xfails** (`known_gaps.toml`). A gap that
   closes turns the run red until its entry is deleted: progress can only
   be recorded, never lost. The [baseline](../progress/compat-baseline.md)
   is the human-readable copy of that file.
5. **Fixtures go through `occ`** on both sides: the real one in the
   reference container, `occ_shim.py` on Enoiko (REST admin API). The
   shim is the seed for running Nextcloud's own Behat suites against
   Enoiko.

6. **Nextcloud's Behat suites**[^nc-integration] run against Enoiko since
   2026-12-23 (`inplace/tests/nc-behat/run.sh`). They sign in with login
   passwords and set the server up through the `testing` app, neither of
   which Enoiko takes from clients, so a small proxy (`door.py`) stands in
   front: it exchanges a login password for an app password and passes
   everything else on unchanged. The suites are fetched at the reference's
   version and are not copied here. They are run by hand, not in CI: more
   than half of the scenarios need `occ` or Nextcloud's own web pages. What
   they show is measured on the reference and pinned in the suite above.
   State: [Behat results](../progress/behat-results.md).

# Deferred, with reason

* **CalDAVTester** is Python-2-era tooling; the existing python-caldav
  suite (`tests/caldav/`) plus the CalDAV scenarios here cover discovery
  and round trips. Revisit with the `/remote.php/dav` calendar work.
* **Real clients** (desktop already in `tests/nextcloudcmd/`, Android,
  iOS, Notes) are the acceptance step before cutover, run against a copy.

# Rejected alternatives

* **Porting Nextcloud's PHP unit tests** — they test Nextcloud's classes,
  not the wire; nothing in them can run against another server.
* **Hand-written expected responses** — they encode what we believe
  Nextcloud does. Recording from the reference encodes what it does.

[^litmus]: litmus WebDAV test suite
[^nc-integration]: Nextcloud Behat integration suites
