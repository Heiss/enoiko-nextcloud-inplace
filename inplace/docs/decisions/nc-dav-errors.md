---
type: Decision
title: "A failed WebDAV request says why in Sabre's words"
description: d:error documents, Nextcloud's sign-in challenge and headers below remote.php and public.php.
tags: [compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T13:28:14Z" }
---

# Context

The desktop client shows its user the `s:message` of a failed request and
tells failures apart by `s:exception`. Upstream answers its JSON error,
plain text or an empty body, so people read "Error transferring … server
replied: Not Found" at best. Nextcloud's own Behat suites check both names
in dozens of places.

# Decision

One layer (`src/inplace/dav/errors.rs`) around the routes of the Nextcloud
surface rewrites failures below `/remote.php/` and `/public.php/`. Handlers
stay as they are.

* **The document** is `d:error` with Sabre's exception for the status and
  upstream's message. For something that is not there it is Nextcloud's
  sentence, made from the address alone, so it says no more than the caller
  already knows.
* **An answer that is no failure of upstream's stays as it is**: XML, HTML,
  and JSON without a `message`, such as the list per file of a bulk upload.
* **Not signed in** is `Basic realm="Nextcloud", charset="UTF-8"`. An
  address nobody serves below `/remote.php/dav/` asks for a sign-in first.
* **Headers** Nextcloud puts on every answer are added, and a file, an
  event or a contact that is fetched is an attachment with its name.
* **Dates** end in `GMT`, the only form HTTP allows. Upstream wrote
  `+0000`.

# Differences from Nextcloud

* The class names of failures inside apps (`OCA\DAV\…`) are used for "too
  large" and "invalid path" only.
* A date that is none is refused with 400; Nextcloud answers 500.
* A disabled account is told 401. Nextcloud says 503, which the desktop
  client shows as maintenance.

Pinned by `test_dav_errors.py` on both targets.
