---
type: Log Entry
title: Nextcloud's own suites, and what they found
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T14:12:00Z" }
---

* **Creation**: Nextcloud's Behat suites run against Enoiko (`inplace/tests/nc-behat/`, [strategy](../decisions/compat-test-strategy.md)); [what passes and what the rest needs](../progress/behat-results.md).
* **Fix**: a share with a person or group allows what its bits say. Whoever got a folder with all rights can delete in it, and whoever got fewer cannot add or move things out ([decision](../decisions/nc-share-rights.md)).
* **Fix**: a deleted folder opens in the clients' trash bin, and single files come back from it ([decision](../decisions/nc-trash-bin.md)).
* **Update**: failed WebDAV requests carry Nextcloud's error document ([decision](../decisions/nc-dav-errors.md)); folders download as an archive ([decision](../decisions/nc-folder-archive.md)); checksums of uploads are kept ([decision](../decisions/nc-checksums.md)); folders have a size ([decision](../decisions/nc-folder-sizes.md)).
* **Update**: share marks, dates set by clients, favourites below a folder, refused names and incomplete uploads are Nextcloud's ([decision](../decisions/nc-files-details.md)); address books can be created with their properties; the provisioning API searches people and lists groups in detail; the people picker offers addresses of contacts.
