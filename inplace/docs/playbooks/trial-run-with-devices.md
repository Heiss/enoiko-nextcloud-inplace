---
type: Playbook
title: Trial run with real devices
description: Move one test account, let an unchanged desktop client, Android phone and iPhone talk to Enoiko, watch, and go back, while Nextcloud stays in use.
tags: [importer, migration, clients]
status: draft
generated: { by: claude-code/claude-opus-5-6, at: "2026-12-23T14:40:00Z" }
---

What the test suites cannot show: that apps which were signed in to Nextcloud
go on with Enoiko under the same address and notice nothing. Nextcloud keeps
running for everybody else. Plan about two hours, and leave the devices
connected for a day.

# Three rules

1. **Only a test account.** Never let a client of a real account talk to the
   trial server under Nextcloud's address. A sync client believes the server:
   a file it uploaded to Enoiko and later does not find in Nextcloud, it
   deletes on the computer.
2. **Only devices without a real account of this Nextcloud.** The address is
   redirected for the whole device, so every account on it lands on Enoiko. A
   spare phone, and a spare computer or a virtual machine.
3. **Nextcloud is only read.** The import gets a database account that cannot
   write, and the data directory mounted read-only.

# 1. In Nextcloud: the test account

The only step that touches Nextcloud, and an ordinary one.

* Create an account, say `trial`, in no group and with nothing shared from
  real accounts.
* Sign the devices in to it as people do: desktop client, Android or iOS app,
  Notes, DAVx⁵ or the iPhone's calendar and contacts, two-factor if you use it.
* Fill it: a few hundred files with folders, umlauts and one file over 100 MB;
  a file with older versions; one in the trash; a favourite; a calendar with a
  repeating event, a task, some contacts, two notes. Switch on automatic
  upload of photos and mark one folder on the phone as available offline.
* Wait until every client says it is done. Note the number of files and one
  file's date.

# 2. The trial server

* A machine or container of its own, with an empty database and storage. Set it
  up as in [Move accounts](import-from-nextcloud.md#before).
* A database account that can only read. In MariaDB:

      CREATE USER 'enoiko_ro' IDENTIFIED BY '…';
      GRANT SELECT ON nextcloud.* TO 'enoiko_ro';

  In PostgreSQL, where Nextcloud lets nobody else connect:

      CREATE ROLE enoiko_ro LOGIN PASSWORD '…';
      GRANT CONNECT ON DATABASE nextcloud TO enoiko_ro;
      GRANT SELECT ON ALL TABLES IN SCHEMA public TO enoiko_ro;

  Then `ENOIKO_NEXTCLOUD_DB_URL=mysql://enoiko_ro:…@<host>/nextcloud`.
* Nothing may leave it: no `OXICLOUD_SMTP_…`,
  `ENOIKO_NEXTCLOUD_FLOW_SCRIPTS` not set,
  `ENOIKO_NEXTCLOUD_FEDERATION_INCOMING=false` and `…_OUTGOING=false`.
* Import the one account, and nothing else. No `--all`, no `shares`:

      enoiko nextcloud import … --user trial

  Read the notes it prints; they say what to expect.
* `OXICLOUD_BASE_URL` is Nextcloud's address, `https://cloud.example.com`.
* A reverse proxy in front of it on port 443, on an IP address of its own, with
  the certificate Nextcloud uses. Do not touch the proxy Nextcloud is behind.

# 3. Send the test devices there

First quit the desktop client and switch the phones to flight mode.

* **Computer**: a line `<trial IP> cloud.example.com` in the hosts file.
* **Phones**: a small DNS server (dnsmasq, Pi-hole) that answers that one name
  with the trial IP and passes everything else on. Enter it as the DNS server
  of the Wi-Fi network on the test phone only. On Android switch "Private DNS"
  off, on an iPhone iCloud Private Relay, and on both mobile data.

Check in the device's browser: `https://cloud.example.com/status.php` answers,
and the request shows up in the trial server's log. Only then start the apps.

# 4. What to look at

Start the desktop client with a log:
`nextcloud --logdir <folder> --logdebug`. Write down each line as yes, no, or
what happened instead.

**In the first minutes, without touching anything**

| | expected |
|---|---|
| every app | no new sign-in, no question about a certificate |
| desktop client | says it is up to date; its activity list shows no download, no upload, no conflict |
| phone, Files | same folders, dates and favourites; the offline folder is not fetched again |
| phone, calendar and contacts | nothing doubled, nothing gone; the repeating event on all its days |
| Notes | same notes and categories |

**Then use it**

| do | expected |
|---|---|
| change a file on the computer | on the phone within a minute, the old version listed |
| change the same file on both, one of them offline | a conflict file, both contents kept |
| rename a folder with many files | the other devices rename it, too, and load nothing |
| delete a file, bring it back from the trash in the app | it is back everywhere |
| take a photo | uploaded once, into the same folder as before |
| upload the large file, cut the Wi-Fi halfway | it goes on and arrives whole |
| make a public link with a password in the app | opens from another network only if the trial address is reachable there; otherwise test it on the computer |
| change an event on the phone and a contact in the web interface | arrive on the other side |
| sign out in one app and in again | the sign-in page works, single sign-on included |
| set a reminder on a file for in ten minutes | push message on the phone |
| leave everything overnight | no error in any app in the morning |

**On the server**: warnings and errors in the log, and requests answered with
404, 405, 501 or 5xx. An unknown path a client asks for is a finding even if
the app shows nothing. Write down path, method, app and version.

A finding becomes an entry in the
[compatibility suite](run-compat-suite.md): first measure what the reference
answers, then fix it. Leave names, addresses and file names of the real
installation out of it.

# 5. Go back

1. Quit the client and the apps on the test devices.
2. Remove the hosts line and the DNS server from the devices.
3. **Remove the account from the test devices** and, on the computer, move
   the synced folder away before the client starts again. Do not let them go on
   with Nextcloud: they know things only the trial server has (rule 1).
4. Stop the trial server and delete its database and storage.
5. In Nextcloud: delete the test account and drop the database user.

Nobody else noticed anything, and there is nothing to undo in Nextcloud.

To run it again, start with step 1 or import again with `--replace`, after
signing the devices in to Nextcloud once more.

# Only a quick look

Without redirecting anything: give the trial server an address of its own and
add it as a second account in the apps. This tests the apps, but not whether a
signed-in client goes on, which is the question here.
