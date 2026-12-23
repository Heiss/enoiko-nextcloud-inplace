---
type: Decision
title: What one request may cost, and what the layer checks beside its caller
description: Limits on work a small request can cause, and checks found missing in the review of 2026-12-23.
tags: [security]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T09:40:00Z" }
---

# Context

The layer reads formats in which a few bytes can ask for a lot of work, and
some of its features act for someone else. A review of `src/inplace/` on
2026-12-23 went through both.

# Decision: work is bounded where it is caused

| input | what it could cause | limit |
|---|---|---|
| request bodies without a limit of their own | memory | `src/inplace/limits.rs`, smaller before the sign-in |
| nested conditions in a DAV `SEARCH` | recursion until the stack ends | 64 levels, then malformed |
| time zones in a subscribed calendar | every event carries its own copy of a large definition | only zones an event uses, and a total for the feed |
| recurring events | a rule that hardly ever matches is searched for years ahead | one second, outside the async threads |
| groups in a vCard | every line compared with every group | looked up in a set |
| previews and the text of notes | whole files in memory | a size, above which there is none |
| answers of Paperless and the push proxy | an open connection, an endless answer | a time and a size |

New code that reads such a format sets its limit in the same change, with a
test that sends the expensive input.

# Decision: acting for someone keeps their limits

* **Impersonation** keeps the ranks and leads back only into a session that
  still lasts ([decision](nc-impersonate.md)). Otherwise an administrator
  could become the owner, or come back after being signed out everywhere.
* **A user lock** takes the right to write ([decision](nc-files-lock.md)):
  readers could have kept the owner from saving.
* **Changes of TOTP** count wrong codes ([decision](nc-totp.md)). A stolen
  session could have tried all of them.
* **An editing session** ends with the account it belongs to
  ([decision](nc-direct-editing.md)).
* **Commands of a rule** get file names and other values as variables, never
  as part of the shell's text ([decision](nc-flow-scripts.md)): a file name
  is chosen by whoever uploads it.
