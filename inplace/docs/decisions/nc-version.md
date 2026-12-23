---
type: Decision
title: The server reports Nextcloud 35.0.4 and Nextcloud's default colour
description: status.php and the capabilities name the version the fork replaces; the theming colour is Nextcloud's default.
tags: [compatibility, clients]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-23T03:30:00Z" }
---

# Context

Upstream Enoiko emulates Nextcloud 28.0.4 (`OXICLOUD_NEXTCLOUD_VERSION`).
The apps enable features by the server's major version, so after the move
they treated the server as three years older than the one they had. The
differential suite masks `version`, which hid it.

Upstream answers its own blue (`#0082c9`) as the theming colour, a
constant rather than a setting; Nextcloud's default is `#00679e`, and the
apps tint themselves with it.

# Decision

* `NextcloudConfig::default` reports 35.0.4 (seam in `src/common/config.rs`);
  `OXICLOUD_NEXTCLOUD_VERSION` still overrides it. Pinned on both targets
  by `test_status.py`.
* Where upstream answers its constant colour, the layer answers
  Nextcloud's default (`src/inplace/capabilities.rs`), pinned by
  `test_client_capabilities.py`. The background stays plain: Nextcloud's
  default background picture is not served.
