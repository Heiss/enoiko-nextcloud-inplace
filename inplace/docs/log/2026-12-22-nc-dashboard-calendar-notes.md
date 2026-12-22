---
type: Log Entry
title: Dashboard widgets for upcoming events and notes
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-22T22:20:00Z" }
---

* **Decision** (draft): [dashboard](../decisions/nc-dashboard.md) gains the `calendar` widget (upcoming events, series expanded with the `rrule` crate) and the `notes` widget, as measured; time spans now count calendar days as PHP does. `test_dashboard.py` passes on both targets.
