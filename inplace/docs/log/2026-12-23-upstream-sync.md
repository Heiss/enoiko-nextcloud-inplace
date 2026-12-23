---
type: Log Entry
title: Upstream Enoiko 4028046 merged, strings apart from upstream's
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T06:25:00Z" }
---

* **Update**: 40 commits of upstream (94 files, 33 of them also changed by the layer) are in. Only the three generated API files conflicted; one struct had a new field. Upstream brings a dialog for name clashes when moving and copying, and secrets from files (`*_FILE`).
* **Update**: the layer's strings for the web pages live in `frontend/src/lib/inplace/locales/`, so sixteen files of upstream are untouched again and one line in the i18n loader replaces them ([seams](../progress/seams.md)). The message for an account that has not moved yet, German and English only so far, is translated into the other fourteen languages.
* **Update**: `upstream-sync` takes upstream's side of generated files by itself ([playbook](../playbooks/upstream-sync.md)).
* **Fix**: the change to a flaky upstream test is gone; upstream repaired it.
