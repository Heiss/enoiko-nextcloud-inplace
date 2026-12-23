---
type: Log Entry
title: The flaky upstream user-listing test, found and fixed
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-23T04:10:00Z" }
---

* **Fix** (upstream test, seam in `seams.md`): `compact_listing_maps_narrow_columns_and_stably_breaks_timestamp_ties` read the first three users of the whole shared database. Its fixture helper stamped every caller's row with the year 9999, and the two pending-SSO tests running beside it use the same helper, so their user landed in the top three whenever its random id sorted higher. The helper now stamps `now()` and the listing test moves only its own rows to the far future. 15 consecutive runs green; to be offered upstream.
