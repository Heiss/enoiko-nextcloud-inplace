---
type: Decision
title: "Import contacts" from a vCard file, the desktop client's file menu entry
description: The Contacts app's import call as measured, advertised through client_integration so the desktop client offers it.
tags: [compatibility]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: "2026-12-23T01:30:00Z" }
---

# Context

The desktop client builds part of its file context menu from the
`client_integration` capability. With the Contacts app (8.10.2 on the
reference) that is "Import contacts" for `text/vcard` files, calling
`POST /ocs/v2.php/apps/contacts/api/v1/import/{fileId}`. Upstream Enoiko
advertised nothing and had no such call.

Measured on the reference (`test_contacts_import.py`, both targets):

* the address book first: `addressBookUri` or the default `contacts`,
  404 "Address book not found";
* then the file: 404 "File not found", 400 "Not a file", 400 "Not a vCard
  file" unless the type is `text/vcard` or the name ends in `.vcf`;
* each `BEGIN:VCARD`…`END:VCARD` block is one card; a card without `UID`
  is skipped (Nextcloud refuses to store it), so is one whose UID the book
  holds;
* 200 with `{"version": 0.1, "tooltip": "Imported n contacts (skipped m
  contacts)"}` in Nextcloud's singular and plural forms.

# Decision

* The call as measured (OCS v1 and v2), the contacts area read-write; the
  file is read with the caller's permissions. Each card is stored by a
  PUT through the layer's own CardDAV handler, so it is kept exactly as a
  client's upload, with the same checks. Files above 16 MiB are refused as
  not a vCard file.
* The `client_integration` block as the reference has it.
