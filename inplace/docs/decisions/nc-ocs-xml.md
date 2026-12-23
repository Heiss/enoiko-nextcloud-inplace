---
type: Decision
title: The OCS API answers in XML unless JSON is asked for
description: What scripts and older libraries read; who gets which format, and the answer for unknown addresses.
tags: [compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T11:25:00Z" }
---

# Context

Every `/ocs/` address answered JSON, whoever asked. Nextcloud's own
integration suites, which read XML, showed it. The apps ask for JSON, but a
script with `curl` written for Nextcloud gets something it cannot parse.

Measured on 35.0.4:

* `format=json` in the query gives JSON; any other value, `JSON` too, XML.
* Without `format` the `Accept` header decides: JSON when
  `application/json` is in it, without parameters, and `application/xml` is
  not. All else is XML.
* True is written `1`, false and null as empty elements, an empty list as
  `<x/>`, and the entries of a list are called `element`.
* Version 1 has `totalitems` and `itemsperpage` in its `meta`.
* An address nobody serves answers status code 998, over HTTP 200 in version
  1 and 404 in version 2.

# Decision

`src/inplace/ocs_format.rs` is a layer around the whole Nextcloud surface. It
turns a handler's JSON into XML on the way out, so upstream's handlers and
the layer's need to know only one format, and a new one cannot forget it.

# Differences from Nextcloud

* Elements come in alphabetical order.
* A key that cannot be the name of an element is written as `element`.
* `totalitems` and `itemsperpage` are not in the JSON of version 1, where
  they are always empty.
