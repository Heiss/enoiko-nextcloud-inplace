---
type: Decision
title: Recipients share on, and links take uploads, beside upstream's roles
description: The share bit and what a link allows are kept in the layer; nobody hands out more than they have, and visitors stay files:ro everywhere but public.php/dav.
tags: [compatibility, clients, security]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T05:20:00Z" }
---

# Context

On Nextcloud a recipient passes on what they got with the share permission,
and a public link can take uploads, up to editing the folder or, as a "file
drop", showing nothing of it. Upstream has neither: only its role `Owner`
may share, and that role also deletes and manages; a link is always a
viewer's grant, and a visitor carries exactly `files:ro`.

Growing upstream's permission model was the first idea (an engine that
checks Nextcloud's bits on each grant). It would change the security core in
a way every upstream merge meets again. Both features fit beside it.

# Decision

**Upstream's roles, grants and visitor scopes stay as they are.** What they
cannot say is kept in the layer and only ever read by the layer's own gates.

## Sharing on

* The share bit (16) is a row beside the grant (`inplace.nc_resharable`).
* `inplace::reshare::require` stands where upstream required
  `Permission::Share` for a user, group or link share. It lets a recipient
  through who holds the bit on the item or a folder above it, for a role
  that allows no more than one they hold **with** that bit, and only where
  they do not take over somebody else's share. A refusal has the audit event
  `nc_reshare.rejected`.
* When the right ends, the database settles what was passed on, as measured:
  shares with people and groups become the owner's, links end. That happens
  when the share is withdrawn or given up and when the recipient leaves the
  group, on every way there (triggers of layer schema step 208). Narrowing
  the share changes nothing about what was passed on, but the recipient can
  no longer edit it.
* Enoiko's share dialog follows (`/api/nextcloud/sharing`): a recipient is
  offered the roles they may give and sees the shares they made, everybody
  else that only the owner can share. A button per person says whether they
  may share on. As in Nextcloud's dialog, who gets to edit may, who only
  looks may not, until somebody changes it.
* The owner sees shares made by others with `reshares=true` and may change
  or end them; they stay whose they are.

## Links that take uploads

* What a link allows are Nextcloud's bits beside it
  (`inplace.nc_link_rights`, step 209); without a row, 17. `permissions` and
  `publicUpload` are read as measured. Setting them needs, through the same
  gate, a role that allows as much.
* Only `/public.php/dav/files/{token}` and `/public.php/webdav` act on them.
  Each request passes two gates: the link's bits, then upstream's handler
  **as the link's maker**, jailed in the shared folder. So a link never does
  more than its maker can at that moment, a deactivated account's links are
  over there, and uploads count against the maker's quota.
* A link without the read bit has its visitor grant taken off the folder.
  Every other way to files (Enoiko's API, previews, archives) asks for that
  grant, so none of them opens it; nothing had to be taught about it.
* Uploads through a file drop never replace anything: a taken name becomes
  `name (2).ext`, and the answer does not say so. `X-NC-Nickname` puts them
  in a folder of that name.
* A file request is such a link that refuses uploads without a name (400). It
  is an attribute of the share (`fileRequest`), kept in
  `inplace.nc_share_meta` (layer schema step 218) and taken over by the
  importer. Made as a share by mail it may have no recipient at first:
  Nextcloud's dialog adds them all afterwards and then has the mails sent.
* Large files come in parts over `/public.php/dav/uploads/{token}/{upload}`,
  kept by upstream's upload handler and put together by the same rules as a
  file sent at once. The page of a link sends parts of 10 MiB, or less where
  the server takes less, and a lost one again. What visitors began and left
  goes after a day, when the next upload to one of that person's links begins.
* A visitor's answer has a fixed list of properties and headers, and errors
  have no text: upstream's name the owner's folders.
* A password is asked for on every request (Basic). Wrong ones are limited
  per address with the login's budget. The cookie of Enoiko's link page
  counts only together with `X-Requested-With`, which other sites cannot
  send.
* The share dialog has the choice per link (view, edit, upload only, request files), the
  page of the link the button, dropping, a new folder, rename and delete.

# Different from Nextcloud on purpose

* An unknown token is 404 on `public.php/dav` (Nextcloud: 503, which clients
  take for maintenance).
* `oc:owner-id` is not told to visitors.
* A `Destination` in another link is refused; Nextcloud takes any token there
  for its own.
* Parts belong to the link they were sent to; on Nextcloud, to the owner,
  whose other links reach them. A link that takes no files takes no parts
  (Nextcloud refuses at the end), and a part must say its size.
* Renaming through a link that may change but not add files is 403
  (Nextcloud: 500).
* Upstream's roles are coarser than the bits. A share with 19 is an
  editor's, so its recipient may pass on 21 too, which they can do
  themselves already.
* The link's maker must still have the right for uploads to work; on
  Nextcloud a link keeps what it had when the maker's share was narrowed.

# Left open

* A recipient who shares on cannot invite somebody by their mail address in
  Enoiko's dialog: that makes an account, which stays with the owner.
* Activity shows an upload through a link as the maker's.

# Tests

`inplace/tests/nc-compat/test_resharing.py` and `test_link_uploads.py` run
against both servers, among them that nobody passes on more than they have.
