---
type: Decision
title: Rules that tag files, as Nextcloud's automated tagging
description: files_automatedtagging and the nine conditions of workflowengine as measured, run from a queue the file tables fill.
tags: [compatibility, performance, security]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-22T22:54:00Z" }
---

# Context

Nextcloud's `files_automatedtagging` gives a new or changed file the tags
of every rule whose conditions it meets. The conditions come from
`workflowengine`. Upstream has neither, so the rules an installation relies
on (for retention or sorting, say) would silently stop at the move.

Measured on the reference (35.0.4, `files_automatedtagging` 6.0.1), pinned
by `inplace/tests/nc-compat/test_flow.py`:

* `/ocs/v{1,2}.php/apps/workflowengine/api/v1/workflows/{global,user}`
  lists, creates, changes and deletes rules. Changing one needs a confirmed
  password, so an app password only reads (403 `Password confirmation is
  required`).
* Nine conditions, all of which have to hold: file name (`is` ignores
  case), MIME type, size, tags, time of day, request URL, client, IP address,
  group. Patterns are PHP's, delimiters included.
* A rule looks at a file or folder that is made, overwritten, renamed,
  moved or copied, and at a folder when something directly in it changes.
  Not at a restore from the trash, a favourite or a tag being assigned. The
  children of a moved folder are not looked at.
* A tag condition counts the tags of every folder above the item. Rules see
  the tags from before the change, so one rule does not set off another.
* The group is that of the acting user, not of the owner; visitors of a
  public link are in none.
* A user's own rules count for that user's changes only. Global rules may
  set invisible and restricted tags, a user's rules only what the user may
  assign.
* A rule with a tag that was deleted sets none of its tags.

# Decision

* **A queue, filled by triggers** (layer schema step 203). Statement
  triggers on `storage.files` and `storage.folders` note each change in its
  own transaction; `src/inplace/flow/engine.rs` matches a moment later, a
  batch per transaction. Every door is covered (DAV, the web UI, shares,
  chunked uploads), a crash loses nothing, and an upload does not wait for a
  rule. While there is no rule nothing is noted.
* **The request travels on the database connection.** Four conditions ask
  about the request, which a trigger cannot see. While a rule has one of them,
  `context.rs` keeps address, URL (without the query, which may carry a
  secret) and client beside the task, and every connection taken from the
  pool gets them as the setting `inplace.request`. Without such a rule this
  costs nothing.
* **Tags as users set them**: the assignment goes through the same function
  as the tag DAV tree, into `nc_systemtag_objects`. A file's ETag does not
  move.
* **Patterns run in `fancy-regex`** with a backtracking limit, because a
  user may write one and it runs on the server for every upload. A pattern
  over the limit does not match.
* **Over OCS, global rules are changed with an administrator's login
  password**, the door the provisioning API has
  ([decision](nc-provisioning.md)). Enoiko's own pages have both: rules for
  everyone under Admin, policies; one's own on the profile page. There tags go
  by name.

* **The importer brings the rules** (`src/inplace/import/flow.rs`): an
  account's own with the account, everyone's with the first import, those
  that ask for a group with the last step, which brings the groups. Tags and
  groups get Enoiko's numbers and names. A tag that no longer exists becomes
  number 0, which no tag has: the rule goes on doing nothing. What came over
  once is not touched again.

# Differences that stay

* A tag appears a moment after the write (usually well under a second)
  instead of within it.
* A folder higher up than the direct parent is not looked at again when
  something deep inside it changes; Nextcloud does so in some cases.
* An IPv6 range never matches an IPv4 address. Nextcloud's answer there is
  arbitrary.
* Rules of other apps (`workflow_script` and the like) are not run: there is
  one operation, automated tagging.

# Rejected

* **Matching inside the upload service**: upstream has several write paths,
  each would be a seam, and a forgotten one would leave files untagged
  without a sign.
* **`regex`**: no look-around or back-references, which patterns taken over
  from Nextcloud may use.
