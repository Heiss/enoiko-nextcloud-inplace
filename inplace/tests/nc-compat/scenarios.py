"""The requests Nextcloud's own clients send, as replayable scenarios.

Each scenario is a short sequence of requests. ``setup`` steps put the
account into a known state and are not compared (their status is only
checked loosely, so a re-run over leftovers still works). ``capture`` steps
are reduced by ``normalize`` and compared against the answer Nextcloud
35.0.4 gave to the same sequence, recorded in ``golden/``.

Bodies are taken from what the clients send, not from the RFCs: the props
the desktop client asks for are the ones whose absence breaks a sync. Where
a body is client-specific the constant names the client.

Every scenario runs once per account in ``ACCOUNTS``: ``bob`` (lower-case
uid) isolates the protocol gaps, ``Alice`` (mixed-case uid) adds the
case-folding blocker on top. A scenario that passes for bob and fails for
Alice is that blocker and nothing else.

Placeholders: ``{user}`` is the uid as Nextcloud spelled it; ``{name}`` for
any value an earlier step saved with ``save``.
"""

from __future__ import annotations

from dataclasses import dataclass, field

ACCOUNTS = ["bob", "Alice"]


@dataclass
class Step:
    method: str
    path: str
    body: str | bytes | None = None
    headers: dict[str, str] = field(default_factory=dict)
    capture: bool = True
    # How to reduce the body: multistatus | json | none
    kind: str = "none"
    # For kind=json: dotted paths whose VALUE is part of the contract.
    exact_paths: list[str] = field(default_factory=list)
    # Response headers compared after normalize.norm_header.
    compare_headers: list[str] = field(default_factory=list)
    # Save values for later steps: {"fileid": "header:OC-FileId"}
    save: dict[str, str] = field(default_factory=dict)
    auth: bool = True


@dataclass
class Scenario:
    id: str
    area: str
    title: str
    steps: list[Step]
    # Concept in the OKF bundle that tracks the work closing this gap.
    roadmap: str = ""


XML = {"Content-Type": "application/xml; charset=utf-8"}

# nextcloud/desktop src/libsync/discoveryphase.cpp — the props a sync run asks for.
DESKTOP_PROPFIND = """<?xml version="1.0"?>
<d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns" xmlns:nc="http://nextcloud.org/ns">
 <d:prop>
  <d:resourcetype/><d:getlastmodified/><d:getcontentlength/><d:getetag/>
  <oc:size/><oc:id/><oc:fileid/><oc:downloadURL/><oc:dDC/><oc:permissions/>
  <oc:checksums/><oc:share-types/><oc:data-fingerprint/>
  <nc:is-encrypted/><nc:lock/><nc:lock-owner/><nc:lock-owner-type/>
  <nc:has-preview/><nc:is-mount-root/>
 </d:prop>
</d:propfind>"""

# nextcloud/android — files list (OCFile props).
ANDROID_PROPFIND = """<?xml version="1.0"?>
<d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns" xmlns:nc="http://nextcloud.org/ns">
 <d:prop>
  <d:displayname/><d:getcontenttype/><d:resourcetype/><d:getcontentlength/>
  <d:getlastmodified/><d:creationdate/><d:getetag/><d:quota-used-bytes/>
  <d:quota-available-bytes/><oc:permissions/><oc:id/><oc:fileid/><oc:size/>
  <oc:favorite/><oc:share-types/><oc:owner-id/><oc:owner-display-name/>
  <oc:comments-unread/><nc:has-preview/><nc:mount-type/><nc:is-encrypted/>
  <nc:note/><nc:sharees/><nc:rich-workspace/><nc:creation_time/><nc:upload_time/>
  <nc:hidden/>
 </d:prop>
</d:propfind>"""

TRASH_PROPFIND = """<?xml version="1.0"?>
<d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns" xmlns:nc="http://nextcloud.org/ns">
 <d:prop>
  <nc:trashbin-filename/><nc:trashbin-original-location/><nc:trashbin-deletion-time/>
  <d:getcontentlength/><d:resourcetype/><oc:fileid/>
 </d:prop>
</d:propfind>"""

VERSIONS_PROPFIND = """<?xml version="1.0"?>
<d:propfind xmlns:d="DAV:" xmlns:nc="http://nextcloud.org/ns">
 <d:prop><d:getcontentlength/><d:getcontenttype/><d:getlastmodified/><d:resourcetype/></d:prop>
</d:propfind>"""

# iOS / macOS accounts and DAVx5: find the principal, then the homes.
PRINCIPAL_PROPFIND = """<?xml version="1.0"?>
<d:propfind xmlns:d="DAV:"><d:prop><d:current-user-principal/><d:principal-URL/></d:prop></d:propfind>"""

HOMESET_PROPFIND = """<?xml version="1.0"?>
<d:propfind xmlns:d="DAV:" xmlns:cal="urn:ietf:params:xml:ns:caldav" xmlns:card="urn:ietf:params:xml:ns:carddav">
 <d:prop>
  <cal:calendar-home-set/><card:addressbook-home-set/><d:displayname/>
  <cal:calendar-user-address-set/><d:resourcetype/>
 </d:prop>
</d:propfind>"""

# DAVx5 collection listing.
CALENDAR_HOME_PROPFIND = """<?xml version="1.0"?>
<d:propfind xmlns:d="DAV:" xmlns:cal="urn:ietf:params:xml:ns:caldav" xmlns:cs="http://calendarserver.org/ns/" xmlns:ic="http://apple.com/ns/ical/">
 <d:prop>
  <d:resourcetype/><d:displayname/><d:current-user-privilege-set/>
  <cal:supported-calendar-component-set/><cs:getctag/><d:sync-token/>
  <ic:calendar-color/><cal:calendar-timezone/>
 </d:prop>
</d:propfind>"""

ADDRESSBOOK_HOME_PROPFIND = """<?xml version="1.0"?>
<d:propfind xmlns:d="DAV:" xmlns:card="urn:ietf:params:xml:ns:carddav" xmlns:cs="http://calendarserver.org/ns/">
 <d:prop>
  <d:resourcetype/><d:displayname/><d:current-user-privilege-set/>
  <cs:getctag/><d:sync-token/><card:addressbook-description/>
 </d:prop>
</d:propfind>"""

# Time-ranged to the fixture's day: the Calendar app seeds a sample event
# into every new account, dated relative to "now".
CAL_QUERY = """<?xml version="1.0"?>
<cal:calendar-query xmlns:d="DAV:" xmlns:cal="urn:ietf:params:xml:ns:caldav">
 <d:prop><d:getetag/><cal:calendar-data/></d:prop>
 <cal:filter><cal:comp-filter name="VCALENDAR"><cal:comp-filter name="VEVENT">
  <cal:time-range start="20260105T000000Z" end="20260106T000000Z"/>
 </cal:comp-filter></cal:comp-filter></cal:filter>
</cal:calendar-query>"""

EVENT = """BEGIN:VCALENDAR\r
VERSION:2.0\r
PRODID:-//nc-compat//EN\r
BEGIN:VEVENT\r
UID:nc-compat-event-1\r
DTSTAMP:20260101T000000Z\r
DTSTART:20260105T100000Z\r
DTEND:20260105T110000Z\r
SUMMARY:compat event\r
END:VEVENT\r
END:VCALENDAR\r
"""

VCARD = """BEGIN:VCARD\r
VERSION:3.0\r
UID:nc-compat-contact-1\r
FN:Compat Contact\r
N:Contact;Compat;;;\r
EMAIL;TYPE=INTERNET:compat@example.com\r
END:VCARD\r
"""

FAVORITE_REPORT = """<?xml version="1.0"?>
<oc:filter-files xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">
 <d:prop><d:getetag/><oc:fileid/><oc:favorite/></d:prop>
 <oc:filter-rules><oc:favorite>1</oc:favorite></oc:filter-rules>
</oc:filter-files>"""

PROPPATCH_FAVORITE = """<?xml version="1.0"?>
<d:propertyupdate xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">
 <d:set><d:prop><oc:favorite>1</oc:favorite></d:prop></d:set>
</d:propertyupdate>"""

FILES = "/remote.php/dav/files/{user}"
OCS_HEADERS = {"OCS-APIRequest": "true", "Accept": "application/json"}


def _reset_dir(path: str) -> list[Step]:
    """Idempotent: remove leftovers of a previous run, then recreate."""
    return [
        Step("DELETE", f"{FILES}/{path}", capture=False),
        Step("MKCOL", f"{FILES}/{path}", capture=False),
    ]


SCENARIOS: list[Scenario] = [
    # ── core: what every client probes before it logs in ─────────────────
    Scenario("core.status", "core", "status.php as probed by every client", [
        Step("GET", "/status.php", kind="json", auth=False,
             exact_paths=["installed", "maintenance", "needsDbUpgrade", "productname", "extendedSupport"]),
    ]),
    Scenario("core.capabilities", "core", "OCS capabilities (feature detection in all apps)", [
        Step("GET", "/ocs/v2.php/cloud/capabilities?format=json", headers=OCS_HEADERS, kind="json",
             exact_paths=["ocs.meta.statuscode"]),
    ]),
    Scenario("core.user", "core", "OCS current user — the uid clients build DAV paths from", [
        Step("GET", "/ocs/v2.php/cloud/user?format=json", headers=OCS_HEADERS, kind="json",
             exact_paths=["ocs.meta.statuscode", "ocs.data.id", "ocs.data.display-name"]),
    ]),
    Scenario("core.login-flow-v2", "core", "Login flow v2 start (desktop + Android account setup)", [
        Step("POST", "/index.php/login/v2", kind="json", auth=False),
    ]),
    Scenario("core.well-known-caldav", "core", "/.well-known/caldav redirect (iOS, DAVx5)", [
        Step("GET", "/.well-known/caldav", auth=False, compare_headers=["Location"]),
    ]),
    Scenario("core.well-known-carddav", "core", "/.well-known/carddav redirect (iOS, DAVx5)", [
        Step("GET", "/.well-known/carddav", auth=False, compare_headers=["Location"]),
    ]),

    # ── files: desktop sync client + Android files app ────────────────────
    Scenario("files.propfind-root", "files", "Desktop client PROPFIND on the account root", [
        Step("PROPFIND", f"{FILES}/", body=DESKTOP_PROPFIND, headers={**XML, "Depth": "0"},
             kind="multistatus"),
    ]),
    Scenario("files.propfind-legacy-webdav", "files", "Legacy /remote.php/webdav endpoint (older clients, WebDAV mounts)", [
        Step("PROPFIND", "/remote.php/webdav/", body=DESKTOP_PROPFIND, headers={**XML, "Depth": "0"},
             kind="multistatus"),
    ]),
    Scenario("files.put-propfind", "files", "Upload, then list as desktop and Android clients", [
        *_reset_dir("compat-files"),
        Step("PUT", f"{FILES}/compat-files/hello.txt", body=b"hello compat\n",
             headers={"Content-Type": "text/plain", "X-OC-Mtime": "1767225600"},
             compare_headers=["OC-ETag", "OC-FileId", "ETag", "X-OC-MTime"]),
        Step("PROPFIND", f"{FILES}/compat-files/", body=DESKTOP_PROPFIND,
             headers={**XML, "Depth": "1"}, kind="multistatus"),
        Step("PROPFIND", f"{FILES}/compat-files/", body=ANDROID_PROPFIND,
             headers={**XML, "Depth": "1"}, kind="multistatus"),
        Step("GET", f"{FILES}/compat-files/hello.txt", compare_headers=["Content-Type", "OC-ETag"]),
    ]),
    Scenario("files.move-copy", "files", "MOVE and COPY with Overwrite semantics", [
        *_reset_dir("compat-mc"),
        Step("PUT", f"{FILES}/compat-mc/a.txt", body=b"a", capture=False),
        Step("COPY", f"{FILES}/compat-mc/a.txt", headers={"Destination": "{base}" + f"{FILES}/compat-mc/b.txt"}),
        Step("MOVE", f"{FILES}/compat-mc/b.txt", headers={"Destination": "{base}" + f"{FILES}/compat-mc/a.txt", "Overwrite": "F"}),
        Step("MOVE", f"{FILES}/compat-mc/b.txt", headers={"Destination": "{base}" + f"{FILES}/compat-mc/c.txt"}),
        Step("PROPFIND", f"{FILES}/compat-mc/", body=DESKTOP_PROPFIND, headers={**XML, "Depth": "1"},
             kind="multistatus"),
    ]),
    Scenario("files.favorites", "files", "Mark a favourite and find it by REPORT (Android, web)", [
        *_reset_dir("compat-fav"),
        Step("PUT", f"{FILES}/compat-fav/star.txt", body=b"*", capture=False),
        Step("PROPPATCH", f"{FILES}/compat-fav/star.txt", body=PROPPATCH_FAVORITE, headers=XML,
             kind="multistatus"),
        Step("REPORT", f"{FILES}/compat-fav/", body=FAVORITE_REPORT, headers=XML, kind="multistatus"),
    ]),
    Scenario("files.trashbin", "files", "Delete, list and restore through the trashbin endpoint", [
        # Reset first, THEN empty the trash: the reset's DELETE of last
        # run's folder would otherwise land in the listing.
        *_reset_dir("compat-trash"),
        Step("DELETE", "/remote.php/dav/trashbin/{user}/trash", capture=False),
        Step("PUT", f"{FILES}/compat-trash/gone.txt", body=b"bye", capture=False),
        Step("DELETE", f"{FILES}/compat-trash/gone.txt"),
        Step("PROPFIND", "/remote.php/dav/trashbin/{user}/trash", body=TRASH_PROPFIND,
             headers={**XML, "Depth": "1"}, kind="multistatus"),
    ], roadmap="/progress/roadmap.md"),
    Scenario("files.versions", "files", "List versions of a file (files_versions)", [
        *_reset_dir("compat-ver"),
        Step("PUT", f"{FILES}/compat-ver/v.txt", body=b"one", capture=False, save={"fileid": "header:OC-FileId"}),
        Step("PUT", f"{FILES}/compat-ver/v.txt", body=b"two", capture=False),
        Step("PROPFIND", "/remote.php/dav/versions/{user}/versions/{fileid_num}", body=VERSIONS_PROPFIND,
             headers={**XML, "Depth": "1"}, kind="multistatus"),
    ], roadmap="/progress/roadmap.md"),
    Scenario("files.chunked-v2", "files", "Chunked upload v2 (desktop client, files > 100 MB)", [
        *_reset_dir("compat-chunk"),
        Step("MKCOL", "/remote.php/dav/uploads/{user}/compat-transfer-1",
             headers={"Destination": "{base}" + f"{FILES}/compat-chunk/big.bin"}),
        Step("PUT", "/remote.php/dav/uploads/{user}/compat-transfer-1/00001", body=b"x" * 1024,
             headers={"Destination": "{base}" + f"{FILES}/compat-chunk/big.bin", "OC-Total-Length": "2048"}),
        Step("PUT", "/remote.php/dav/uploads/{user}/compat-transfer-1/00002", body=b"y" * 1024,
             headers={"Destination": "{base}" + f"{FILES}/compat-chunk/big.bin", "OC-Total-Length": "2048"}),
        Step("MOVE", "/remote.php/dav/uploads/{user}/compat-transfer-1/.file",
             headers={"Destination": "{base}" + f"{FILES}/compat-chunk/big.bin", "OC-Total-Length": "2048",
                      "X-OC-Mtime": "1767225600"},
             compare_headers=["OC-ETag", "OC-FileId", "X-OC-MTime"]),
        Step("PROPFIND", f"{FILES}/compat-chunk/big.bin", body=DESKTOP_PROPFIND,
             headers={**XML, "Depth": "0"}, kind="multistatus"),
    ]),

    # ── dav: calendar / contacts discovery as phones do it ───────────────
    Scenario("dav.principal-discovery", "dav", "Principal and home-set discovery (iOS, macOS, DAVx5)", [
        Step("PROPFIND", "/remote.php/dav/", body=PRINCIPAL_PROPFIND, headers={**XML, "Depth": "0"},
             kind="multistatus"),
        Step("PROPFIND", "/remote.php/dav/principals/users/{user}/", body=HOMESET_PROPFIND,
             headers={**XML, "Depth": "0"}, kind="multistatus"),
    ], roadmap="/progress/roadmap.md"),
    Scenario("caldav.calendar-home", "caldav", "List calendars in the calendar home (DAVx5)", [
        Step("PROPFIND", "/remote.php/dav/calendars/{user}/", body=CALENDAR_HOME_PROPFIND,
             headers={**XML, "Depth": "1"}, kind="multistatus"),
    ], roadmap="/progress/roadmap.md"),
    Scenario("caldav.event-roundtrip", "caldav", "PUT an event into the default calendar, then calendar-query", [
        Step("DELETE", "/remote.php/dav/calendars/{user}/personal/nc-compat-event-1.ics", capture=False),
        Step("PUT", "/remote.php/dav/calendars/{user}/personal/nc-compat-event-1.ics", body=EVENT,
             headers={"Content-Type": "text/calendar; charset=utf-8"}, compare_headers=["ETag"]),
        Step("REPORT", "/remote.php/dav/calendars/{user}/personal/", body=CAL_QUERY,
             headers={**XML, "Depth": "1"}, kind="multistatus"),
    ], roadmap="/progress/roadmap.md"),
    Scenario("carddav.addressbook-home", "carddav", "List address books (DAVx5, iOS)", [
        Step("PROPFIND", "/remote.php/dav/addressbooks/users/{user}/", body=ADDRESSBOOK_HOME_PROPFIND,
             headers={**XML, "Depth": "1"}, kind="multistatus"),
    ], roadmap="/progress/roadmap.md"),
    Scenario("carddav.vcard-roundtrip", "carddav", "PUT a vCard into the default address book and read it back", [
        Step("DELETE", "/remote.php/dav/addressbooks/users/{user}/contacts/nc-compat-contact-1.vcf", capture=False),
        Step("PUT", "/remote.php/dav/addressbooks/users/{user}/contacts/nc-compat-contact-1.vcf", body=VCARD,
             headers={"Content-Type": "text/vcard; charset=utf-8"}, compare_headers=["ETag"]),
        Step("GET", "/remote.php/dav/addressbooks/users/{user}/contacts/nc-compat-contact-1.vcf",
             compare_headers=["Content-Type"]),
    ], roadmap="/progress/roadmap.md"),

    # ── apps: Notes, sharing, notifications ───────────────────────────────
    Scenario("notes.list", "notes", "Notes app API v1: list notes (Notes for Android / iOS)", [
        Step("GET", "/index.php/apps/notes/api/v1/notes", headers={"Accept": "application/json"}, kind="json"),
    ], roadmap="/progress/roadmap.md"),
    Scenario("notes.settings", "notes", "Notes app API v1: settings (notes folder, file suffix)", [
        Step("GET", "/index.php/apps/notes/api/v1/settings", headers={"Accept": "application/json"},
             kind="json", exact_paths=["fileSuffix", "notesPath"]),
    ], roadmap="/progress/roadmap.md"),
    Scenario("sharing.list", "sharing", "OCS share API: list my shares (all clients' share sheet)", [
        Step("GET", "/ocs/v2.php/apps/files_sharing/api/v1/shares?format=json", headers=OCS_HEADERS,
             kind="json", exact_paths=["ocs.meta.statuscode"]),
    ], roadmap="/progress/roadmap.md"),
    Scenario("sharing.public-link", "sharing", "OCS share API: create a public link", [
        *_reset_dir("compat-share"),
        Step("PUT", f"{FILES}/compat-share/s.txt", body=b"s", capture=False),
        Step("POST", "/ocs/v2.php/apps/files_sharing/api/v1/shares?format=json",
             body="path=/compat-share/s.txt&shareType=3",
             headers={**OCS_HEADERS, "Content-Type": "application/x-www-form-urlencoded"},
             kind="json", exact_paths=["ocs.meta.statuscode", "ocs.data.share_type", "ocs.data.path",
                                       "ocs.data.permissions", "ocs.data.item_type"]),
    ], roadmap="/progress/roadmap.md"),
    Scenario("notifications.list", "notifications", "Notifications v2 (desktop tray, Android push setup)", [
        Step("GET", "/ocs/v2.php/apps/notifications/api/v2/notifications?format=json", headers=OCS_HEADERS,
             kind="json", exact_paths=["ocs.meta.statuscode"]),
    ], roadmap="/progress/roadmap.md"),
]

BY_ID = {s.id: s for s in SCENARIOS}
