---
type: Decision
title: Shares by mail as upstream links that remember their recipient
description: Nextcloud's sharebymail (shareType 4) mapped onto Enoiko's public links.
tags: [sharing, compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-22T16:00:00Z" }
---

# Context

When an address is typed into the share sheet of the web UI or of the
apps, Nextcloud's sharebymail app makes a share with `shareType=4`: a
public link that remembers whom it was sent to, and mails the link there.
Enoiko answered 400 for that type.

Measured on the reference (35.0.4):

* `POST shares` with `shareType=4` and `shareWith=<address>`: 200, a
  link-like share with `share_type 4`, `share_with` and
  `share_with_displayname` the address, `mail_send 1`, a `token`, no `url`.
* No address: 403 "Share recipient should not be empty". Not an address:
  404 "Please specify a valid email address". The same item to the same
  address again: 403 "Failed to create share."
* Password, note and expiry are taken as for links; the password goes to
  the recipient in a mail of its own (`send_password_by_mail`).
* If the mail cannot be sent, the share is withdrawn and the call fails
  with "Failed to send share by email."
* The mail with the link has the note and the last day. A password or a note
  set later is mailed then, a new last day is not. `sendMail=false` sends
  nothing, and `POST shares/{id}/send-email` sends the mail with the link
  again (for a link without a recipient it answers 200 and does nothing).
* Several addresses are one share: the attribute `shareWith`/`emails` lists
  them all, and they do not see each other.

# Decision

* A share by mail is an upstream link (`ShareService`) plus a row in
  `inplace.nc_mail_shares` (layer schema step 16) with the address. List,
  update and delete go through the link paths and show it as type 4.
* Mail goes through the instance's mail sender (SMTP settings). Without
  one the share stands unmailed, as on a Nextcloud without mail set up;
  with one that fails, the share is withdrawn as on Nextcloud.
* The mails are Nextcloud's: the link, the password on its own, a note added
  later. Several addresses are kept with the share (layer schema step 207),
  50 at most, and each gets a mail of their own.
* The mail comes from the server and names the sender's address in its text.
  Nextcloud sets `Reply-To`, which upstream's mail port has no field for.
* The importer writes the same row for Nextcloud's type-4 shares, so they
  stay shares by mail after the move.
* The capability says so, `upload_files_drop` included: a share by mail takes
  uploads as [links do](nc-resharing-and-link-uploads.md).

# Consequences

Pinned by `test_share_by_mail.py` on both targets and unit tests in
`src/inplace/share_mail.rs`.
