#!/usr/bin/env python3
"""Fill the reference Nextcloud with the data the importer has to bring over.

Everything goes in the way it does in real life: files over WebDAV, calendar
objects over CalDAV, shares over OCS, accounts and app passwords over `occ`.
So the database holds what Nextcloud itself writes, not what we think it
writes. While seeding, the script records what a client would read back
(`--out`), and `verify.py` later asks Enoiko the same questions.

NOT real secrets: every credential here exists only in throwaway containers.
Standard library only.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import http.cookiejar
import io
import json
import re
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
import zipfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from client import Client, oauth_token, q, theming, totp  # noqa: E402
from idp import Idp, browse  # noqa: E402

FIXTURES = HERE.parents[2] / "tests" / "fixtures"

ACCOUNTS = [
    # Mixed case, password login: the account the detailed checks use.
    {"uid": "Alice", "password": "ImportAlice1!", "display_name": "Alice Uppercase",
     "email": "alice@example.com", "quota": "5 GB"},
    {"uid": "bob", "password": "ImportBob1!", "display_name": "bob", "email": "bob@example.com"},
    # No e-mail address: Nextcloud allows it, Enoiko's accounts need one.
    {"uid": "Carol.Smith", "password": "ImportCarol1!", "display_name": "Carol Smith", "email": None},
    # Disabled in Nextcloud; must arrive disabled.
    {"uid": "dave", "password": "ImportDave1!", "display_name": "Dave", "email": "dave@example.com",
     "disabled": True},
    # A uid Enoiko usernames cannot hold: must be refused with a reason.
    {"uid": "eve space", "password": "ImportEve1!", "display_name": "Eve", "email": "eve@example.com"},
]
# Sign in through OpenID Connect only (app user_oidc): no local password.
# Nextcloud still remembers Frank's sign-in, so his identity comes over; of
# Gina's it forgot the subject, as it does with sessions that ended.
OIDC = [
    {"uid": "Frank", "display_name": "Frank Sso", "email": "frank@example.com", "sub": "sub-frank",
     "remembered": True},
    {"uid": "gina", "display_name": "Gina Sso", "email": "gina@example.com", "sub": "sub-gina",
     "remembered": False},
]
IDP_PORT = 1099
# Of a phone that does not exist.
DEVICE_KEY = """-----BEGIN PUBLIC KEY-----
MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAvSCKwVP/3zydUd02FdFv
Q0oWN/WqR4VaDVcizmODTUt0b84rDQb7a/cMr7wduB/IQniVqVMF81sNLd5h+t9m
AxuUcM9XW84duZSDVX/alRh9cPjmbVPXTyzXXTp6BrhR29RBaf4a/a8mtfeakhKX
k6vu83t5JRSePX5GlQDxLd5g6O39SpyhEvyAwP9noE+mXCAOUKHqZfBwylw+nyyk
pa7fsb+CRFxj0M+ZAy2hPUjAaNlWpYf+mgy5t8oIT9Az3wk8AzlyOFnRka98IpK7
//PO8CxeSeqqd9jndnxMDBE2H9yNs8Ueu643nlAecee+PMWXgJHjHrsVzKzMmzKq
VwIDAQAB
-----END PUBLIC KEY-----"""

# An address on the own network, which the report has to point out.
# Another server, played by verify.py.
PEER = "http://127.0.0.1:8098"
PAPERLESS = {"url": "http://192.168.7.7:8000", "token": "0123456789abcdef0123456789abcdef01234567"}
T0 = 1_600_000_000  # 2020-09-13; every mtime below is relative to it


def docx() -> bytes:
    return (FIXTURES / "doc-date.docx").read_bytes()


def zip_bytes() -> bytes:
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as z:
        z.writestr(zipfile.ZipInfo("inside/readme.txt"), "zipped\n")
    return buf.getvalue()


def noise(seed: str, size: int) -> bytes:
    """Deterministic, incompressible bytes."""
    return hashlib.shake_256(seed.encode()).digest(size)


def files_for(uid: str) -> dict[str, list[tuple[bytes, int]]]:
    """path → contents in upload order, each with its mtime. More than one
    entry makes Nextcloud keep the earlier ones as versions."""
    fx = lambda n: (FIXTURES / n).read_bytes()  # noqa: E731
    out: dict[str, list[tuple[bytes, int]]] = {
        "Documents/report.docx": [(docx(), T0 + 10)],
        "Documents/letter.odt": [(fx("doc-date.odt"), T0 + 20)],
        "Documents/scan.pdf": [(fx("doc-date.pdf"), T0 + 30)],
        "Documents/notes.txt": [(f"{uid}: version {i}\n".encode() * (i + 1), T0 + 100 + i * 5000)
                                for i in range(4)],
        "Documents/plan.md": [(f"# Plan of {uid}\n\n- rev {i}\n".encode(), T0 + 200 + i * 90000)
                              for i in range(3)],
        "Photos/2020/exif.jpg": [(fx("exif-sample.jpg"), T0 + 40)],
        "Photos/2020/green.png": [(fx("green-image.png"), T0 + 50), (fx("blue-image.png"), T0 + 7000)],
        "Photos/clip.mp4": [(fx("container-video.mp4"), T0 + 60)],
        "Music/song.mp3": [(fx("id3-sample.mp3"), T0 + 70)],
        "Notes/Shopping list.md": [(b"# Shopping\n- milk\n", T0 + 80)],
        "archive.zip": [(zip_bytes(), T0 + 90)],
        "empty.bin": [(b"", T0 + 95)],
        ".hidden": [(b"dotfile\n", T0 + 96)],
        # Names that go wrong when a path is escaped, split or folded.
        "Umlaute äöü ß/Übergröße & Co. 100%.txt": [(b"umlauts\n", T0 + 97)],
        "emoji \U0001f389/party \U0001f973.txt": [(b"emoji\n", T0 + 98)],
        "semi;colon #hash +plus 'quote'.txt": [(b"punctuation\n", T0 + 99)],
        "a/b/c/d/e/f/deep.txt": [(b"deep\n", T0 + 101)],
        f"{'long-' * 40}name.txt": [(b"long name\n", T0 + 102)],
        # Same bytes twice, and the same bytes in every account.
        "dup/one.bin": [(noise("shared", 300_000), T0 + 103)],
        "dup/two.bin": [(noise("shared", 300_000), T0 + 104)],
        # 1971 and in the future: both occur in real trees.
        "old.txt": [(b"epoch\n", 86_400 * 400)],
        "future.txt": [(b"future\n", 4_000_000_000)],
    }
    if uid == "Alice":
        out["big.bin"] = [(noise("big", 12_000_000), T0 + 105)]
    return out


CAL = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Seed//Client 1.0//EN\r\n%s\r\nEND:VCALENDAR\r\n"


def cal(*lines: str) -> bytes:
    return (CAL % "\r\n".join(lines)).encode()


def calendar_objects(uid: str) -> dict[str, bytes]:
    p = uid.replace(" ", "-").lower()
    return {
        f"{p}-simple.ics": cal(
            "BEGIN:VEVENT", f"UID:{p}-simple", "DTSTAMP:20260101T000000Z",
            "DTSTART:20260310T090000Z", "DTEND:20260310T100000Z",
            "SUMMARY:Dentist äöü", "LOCATION:Main St\\, 5", "BEGIN:VALARM", "ACTION:DISPLAY",
            "DESCRIPTION:Reminder", "TRIGGER:-PT15M", "END:VALARM", "END:VEVENT"),
        f"{p} Urlaub ü.ics": cal(
            "BEGIN:VEVENT", f"UID:{p}-allday", "DTSTAMP:20260101T000000Z",
            "DTSTART;VALUE=DATE:20260401", "DTEND;VALUE=DATE:20260403", "SUMMARY:Trip", "END:VEVENT"),
        # A series with a moved instance: two VEVENTs in one object.
        f"{p}-series.ics": cal(
            "BEGIN:VTIMEZONE", "TZID:Europe/Berlin", "BEGIN:STANDARD", "DTSTART:19701025T030000",
            "RRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU", "TZOFFSETFROM:+0200", "TZOFFSETTO:+0100",
            "TZNAME:CET", "END:STANDARD", "BEGIN:DAYLIGHT", "DTSTART:19700329T020000",
            "RRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU", "TZOFFSETFROM:+0100", "TZOFFSETTO:+0200",
            "TZNAME:CEST", "END:DAYLIGHT", "END:VTIMEZONE",
            "BEGIN:VEVENT", f"UID:{p}-series", "DTSTAMP:20260101T000000Z",
            "DTSTART;TZID=Europe/Berlin:20260105T180000", "DTEND;TZID=Europe/Berlin:20260105T190000",
            "RRULE:FREQ=WEEKLY;COUNT=20", "EXDATE;TZID=Europe/Berlin:20260119T180000",
            "SUMMARY:Training", "END:VEVENT",
            "BEGIN:VEVENT", f"UID:{p}-series", "DTSTAMP:20260101T000000Z",
            "RECURRENCE-ID;TZID=Europe/Berlin:20260112T180000",
            "DTSTART;TZID=Europe/Berlin:20260113T200000", "DTEND;TZID=Europe/Berlin:20260113T210000",
            "SUMMARY:Training (moved)", "END:VEVENT"),
        # The object's name is not its UID: Android and iOS do this.
        f"{p}-4F1B.ics": cal(
            "BEGIN:VEVENT", f"UID:{p}-other-uid@phone", "DTSTAMP:20260101T000000Z",
            "DTSTART:20260501T120000Z", "DURATION:PT1H", "SUMMARY:From the phone", "END:VEVENT"),
    }


def party(start: str, guest: str, *more: str) -> list[str]:
    return ["BEGIN:VEVENT", "UID:party", "DTSTAMP:20260101T000000Z", *more, f"DTSTART;TZID=Europe/Berlin:{start}",
            "DURATION:PT1H", "SUMMARY:Party", "ORGANIZER:mailto:alice@example.com",
            f"ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:{guest}@example.net", "END:VEVENT"]


# Guests without an account answer by the links in their mail: one is invited
# to the series, the other to one evening of it.
PARTY = cal(*party("20990310T180000", "guest", "RRULE:FREQ=DAILY;COUNT=5"),
            *party("20990311T200000", "other", "RECURRENCE-ID;TZID=Europe/Berlin:20990311T180000"))


def todo_objects(uid: str) -> dict[str, bytes]:
    p = uid.lower()
    return {
        f"{p}-todo.ics": cal(
            "BEGIN:VTODO", f"UID:{p}-todo", "DTSTAMP:20260101T000000Z", "SUMMARY:Buy paint",
            "DUE:20260601T100000Z", "PRIORITY:1", "STATUS:NEEDS-ACTION", "END:VTODO"),
        f"{p}-done.ics": cal(
            "BEGIN:VTODO", f"UID:{p}-done", "DTSTAMP:20260101T000000Z", "SUMMARY:Call back",
            "STATUS:COMPLETED", "COMPLETED:20260102T080000Z", "PERCENT-COMPLETE:100", "END:VTODO"),
    }


# Phones and Thunderbird name objects as they like, so not all names are UIDs.
def cards(uid: str) -> dict[str, bytes]:
    p = uid.lower()
    photo = base64.b64encode((FIXTURES / "green-image.png").read_bytes()[:3000]).decode()
    return {
        f"{p}-erika.vcf": (
            "BEGIN:VCARD\r\nVERSION:3.0\r\nPRODID:-//Seed//EN\r\n"
            f"UID:{p}-erika\r\nFN:Erika Müller\r\nN:Müller;Erika;;;\r\n"
            "EMAIL;TYPE=HOME:erika@example.com\r\nEMAIL;TYPE=WORK:erika@work.example.com\r\n"
            "TEL;TYPE=CELL:+49 170 0000000\r\nADR;TYPE=HOME:;;Weg 1;Berlin;;10115;Germany\r\n"
            "ORG:Example GmbH;Sales\r\nBDAY:19800102\r\nNOTE:Line one\\nline two\r\n"
            "CATEGORIES:Family,Work\r\nX-SOCIALPROFILE;TYPE=mastodon:https://example.com/@erika\r\n"
            "END:VCARD\r\n").encode(),
        f"{p} Photo.vcf": (
            "BEGIN:VCARD\r\nVERSION:4.0\r\n"
            f"UID:{p}-photo\r\nFN:Photo Person\r\nPHOTO:data:image/png;base64,{photo}\r\n"
            "BDAY:--0229\r\nANNIVERSARY:20100607\r\nTEL;TYPE=cell;PREF=1:+49 170 1111111\r\n"
            "END:VCARD\r\n").encode(),
    }


class Seeder:
    def __init__(self, base_url: str, container: str):
        self.base = base_url.rstrip("/")
        self.container = container
        self.expected: dict = {"users": {}, "refused": ["eve space"], "shares": []}

    def occ(self, *args: str, env: dict | None = None, stdin: str | None = None) -> str:
        cmd = ["docker", "exec", "-i", "-u", "www-data"]
        for k, v in (env or {}).items():
            cmd += ["-e", f"{k}={v}"]
        cmd += [self.container, "php", "occ", "--no-interaction", *args]
        r = subprocess.run(cmd, capture_output=True, text=True, input=stdin)
        if r.returncode != 0:
            raise SystemExit(f"occ {' '.join(args)}: {r.stdout}{r.stderr}")
        return r.stdout

    def create(self, u: dict):
        self.occ("user:add", "--password-from-env", f"--display-name={u['display_name']}", u["uid"],
                 env={"OC_PASS": u["password"]})
        if u.get("email"):
            self.occ("user:setting", u["uid"], "settings", "email", u["email"])
        if u.get("quota"):
            self.occ("user:setting", u["uid"], "files", "quota", u["quota"])

    def token(self, u: dict, name: str) -> str:
        out = self.occ("user:auth-tokens:add", f"--name={name}", "--password-from-env", u["uid"],
                       env={"OC_PASS": u["password"]})
        return out.strip().splitlines()[-1].strip()

    def fill(self, u: dict) -> dict:
        """One account's own data. Returns what a client reads back."""
        uid = u["uid"]
        token = self.token(u, "Pixel 9 (Nextcloud Android)")
        second = self.token(u, "Desktop")
        # The first login with the password makes Nextcloud create the default
        # calendar and address book; an app password does not count as one.
        Client(self.base, uid, u["password"]).request(
            "GET", "/ocs/v2.php/cloud/user?format=json", ok=(200,))
        c = Client(self.base, uid, token)

        for path, revs in files_for(uid).items():
            c.mkdirs(path.rsplit("/", 1)[0] if "/" in path else "")
            for body, mtime in revs:
                c.put_file(path, body, mtime)
        c.mkdirs("Empty folder")
        for path in ("Documents/plan.md", "Photos"):
            c.favorite(path)

        # Trash: a file, two files of one name, and a folder with content.
        c.mkdirs("Trashed folder/sub")
        c.put_file("Trashed folder/sub/inner.txt", b"inner\n", T0 + 300)
        c.put_file("gone.txt", b"first gone\n", T0 + 301)
        c.delete_file("gone.txt")
        c.put_file("gone.txt", b"second gone\n", T0 + 302)
        c.put_file("Documents/draft.txt", b"draft 1\n", T0 + 303)
        c.put_file("Documents/draft.txt", b"draft 2, longer\n", T0 + 9303)
        c.delete_file("Documents/draft.txt")
        c.delete_file("Trashed folder")
        import time
        time.sleep(1.1)  # the second gone.txt gets its own deletion second
        c.delete_file("gone.txt")

        cals = f"/remote.php/dav/calendars/{q(uid)}"
        c.request("MKCALENDAR", f"{cals}/work/", body=(
            '<?xml version="1.0"?><c:mkcalendar xmlns:d="DAV:" '
            'xmlns:c="urn:ietf:params:xml:ns:caldav" xmlns:a="http://apple.com/ns/ical/">'
            "<d:set><d:prop><d:displayname>Work &amp; Co</d:displayname>"
            "<a:calendar-color>#FF7A66</a:calendar-color></d:prop></d:set></c:mkcalendar>"
        ).encode(), ok=(201,))
        for name, body in calendar_objects(uid).items():
            c.request("PUT", f"{cals}/personal/{q(name)}", body=body, ok=(201,),
                      headers={"Content-Type": "text/calendar; charset=utf-8"})
        if uid == "Alice":
            c.request("PUT", f"{cals}/personal/party.ics", body=PARTY, ok=(201,),
                      headers={"Content-Type": "text/calendar; charset=utf-8"})
        for name, body in todo_objects(uid).items():
            c.request("PUT", f"{cals}/work/{q(name)}", body=body, ok=(201,),
                      headers={"Content-Type": "text/calendar; charset=utf-8"})
        # Deleted again: sits in Nextcloud's calendar trashbin.
        c.request("PUT", f"{cals}/work/deleted.ics", ok=(201,), body=cal(
            "BEGIN:VEVENT", f"UID:{uid.lower()}-deleted", "DTSTAMP:20260101T000000Z",
            "DTSTART:20260310T090000Z", "SUMMARY:Cancelled", "END:VEVENT"),
            headers={"Content-Type": "text/calendar; charset=utf-8"})
        c.request("DELETE", f"{cals}/work/deleted.ics", ok=(204,))
        # Nobody answers at a reserved name; the settings are what matters.
        c.subscribe("holidays", "<cs:source><d:href>webcal://feeds.invalid/h.ics?a=1&amp;b=2</d:href></cs:source>"
                                "<d:displayname>Holidays &amp; more</d:displayname>"
                                "<a:calendar-color>#0082C9</a:calendar-color><a:refreshrate>PT4H</a:refreshrate>"
                                "<a:calendar-order>3</a:calendar-order><cs:subscribed-strip-alarms/>")
        c.subscribe("bare", "<cs:source><d:href>https://feeds.invalid/b.ics</d:href></cs:source>"
                            "<d:displayname>Bare</d:displayname>")
        books = f"/remote.php/dav/addressbooks/users/{q(uid)}"
        for name, body in cards(uid).items():
            c.request("PUT", f"{books}/contacts/{q(name)}", body=body, ok=(201,),
                      headers={"Content-Type": "text/vcard; charset=utf-8"})

        plan = "Documents/plan.md"
        tree = c.tree()
        c.label_version(tree[plan]["fileid"], min(c.versions({plan: tree[plan]})[plan]), "First draft")
        # Before the tree is read again: a tag changes the file's ETag.
        c.request("POST", "/remote.php/dav/systemtags/", ok=(201,), body=json.dumps(
            {"name": f"von {uid}", "userVisible": True, "userAssignable": True}).encode(),
            headers={"Content-Type": "application/json"})
        for path, tag in ((plan, "Wichtig 📌"), ("Photos", "Wichtig 📌"), (plan, f"von {uid}")):
            c.tag(tree[path]["fileid"], tag)
        # Only an admin assigns the other two, and only admins see "Hidden".
        for where in ("name = 'Hidden'", "name = 'Wichtig 📌' AND editable = 0"):
            self.sql("INSERT INTO oc_systemtag_object_mapping (objectid, objecttype, systemtagid)"
                     f" SELECT '{tree[plan]['fileid']}', 'files', id FROM oc_systemtag WHERE {where}")

        reminders = {p: c.reminder(tree[p]["fileid"], due) for p, due in
                     ((plan, "2099-06-01T08:30:00+00:00"), ("Photos", "2098-01-01T00:00:00+00:00"))}

        extras = {}
        if uid == "bob":
            # In another folder, which the Notes app would not find otherwise.
            c.mkdirs("Zettel")
            c.put_file("Zettel/Einkauf.txt", b"Milch\n", T0 + 110)
            c.notes_settings(notesPath="Zettel", fileSuffix=".txt")
            c.request("PUT", "/index.php/apps/files/api/v1/config/show_hidden", ok=(200,), body=b'{"value": true}',
                      headers={"Content-Type": "application/json"})
            c.request("PUT", "/ocs/v2.php/apps/integration_paperless/config", ok=(200,), headers={
                "Content-Type": "application/json"}, body=json.dumps(PAPERLESS).encode())
            c.arrange("personal", order="7", free="")
            c.arrange("work", hidden="", order="2")
            c.arrange("bare", hidden="")
        if uid == "Alice":
            c.set_picture((FIXTURES / "green-image.png").read_bytes())
            c.request("PUT", "/index.php/apps/photos/api/v1/config/photosSourceFolders", ok=(200,),
                      headers={"Content-Type": "application/json"},
                      body=json.dumps({"value": json.dumps(["/Photos/2020", "/Documents"])}).encode())
            extras["lock"] = ["Documents/letter.odt", c.lock("Documents/letter.odt",
                                                             tree["Documents/letter.odt"]["fileid"])]
        if uid in ("Alice", "bob"):
            extras["phone"] = c.register_phone(DEVICE_KEY)
        if uid == "bob":
            for key, value in {"phone": "+4915112345678", "website": "https://bob.example.org", "role": "Baumeister",
                               "biography": "Kann ich das schaffen?\nJa!", "birthdate": "1980-05-17",
                               "pronouns": "er/ihm"}.items():
                self.occ("user:profile", uid, key, value)
            self.occ("user:setting", uid, "core", "timezone", "Europe/Berlin")
            Client(self.base, "admin", "CompatAdmin1!").request(
                "PUT", f"/ocs/v2.php/cloud/users/{uid}", ok=(200,), headers={"Content-Type": "application/json"},
                body=json.dumps({"key": "additional_mail", "value": "bob@home.example.org"}).encode())
            own = Client(self.base, uid, u["password"])
            for path, data in ((f"cloud/users/{uid}", {"key": "phoneScope", "value": "v2-private"}),
                               (f"cloud/users/{uid}", {"key": "roleScope", "value": "v2-published"}),
                               (f"profile/{uid}", {"paramId": "biography", "visibility": "hide"}),
                               (f"profile/{uid}", {"paramId": "phone", "visibility": "show"})):
                own.request("PUT", f"/ocs/v2.php/{path}", ok=(200,), body=json.dumps(data).encode(),
                            headers={"Content-Type": "application/json"})
        extras |= {"paperless": PAPERLESS if uid == "bob" else None, "notes_settings": c.notes_settings(), "shows_hidden": uid == "bob",
                   "language": json.loads(c.request("GET", "/ocs/v2.php/cloud/user?format=json")[1])
                   ["ocs"]["data"]["language"], "own_picture": uid == "Alice"}

        dashboard = c.dashboard(["calendar", "files-favorites", "notes"], ["status"]
                                if uid == "bob" else [])

        c.album("Sommer & Strand", "Photos/clip.mp4", "Photos/2020/green.png", "Photos/2020/exif.jpg",
                location="Münster")
        c.album("Family")

        return {
            **extras,
            "reminders": reminders,
            "dashboard": dashboard,
            "password": u["password"],
            "app_passwords": [token, second],
            "display_name": u["display_name"],
            "email": u.get("email"),
            "sha256": {p: hashlib.sha256(r[-1][0]).hexdigest() for p, r in files_for(uid).items()},
            **c.account(),
        }

    def oidc_accounts(self):
        """Accounts user_oidc makes of real sign-ins, which leave rows in
        oc_user_oidc and none in oc_users."""
        gateway = subprocess.run(
            ["docker", "inspect", "-f", "{{range .NetworkSettings.Networks}}{{.Gateway}}{{end}}",
             self.container], check=True, capture_output=True, text=True).stdout.strip()
        idp = Idp(gateway, IDP_PORT)
        self.expected["idp"] = {"host": gateway, "port": IDP_PORT, "issuer": idp.issuer}
        self.occ("config:system:set", "allow_local_remote_servers", "--value=true", "--type=boolean")
        self.occ("config:app:set", "user_oidc", "allow_insecure_http", "--value=1", "--type=boolean")
        self.occ("user_oidc:provider", "sso", "--clientid=nc", "--clientsecret=not-a-secret",
                 f"--discoveryuri={idp.issuer}.well-known/openid-configuration",
                 "--unique-uid=0", "--mapping-uid=preferred_username", "--mapping-display-name=display")

        def sign_in(uid: str, **claims):
            idp.login(name=uid, **claims)
            for _ in range(60):  # the web server caches settings occ changed
                url, page = browse(f"{self.base}/apps/user_oidc/login/1")
                if f'data-user="{uid}"' in page:
                    return
                time.sleep(1)
            raise SystemExit(f"signing in as {uid} ended at {url}")

        # A local account can sign in this way too, and stays a local one.
        carol = next(u for u in ACCOUNTS if u["uid"] == "Carol.Smith")
        sign_in(carol["uid"], sub="sub-carol", email=carol["email"], display=carol["display_name"])
        for u in OIDC:
            sign_in(u["uid"], sub=u["sub"], email=u["email"], display=u["display_name"])
            if not u["remembered"]:
                self.sql(f"DELETE FROM oc_user_oidc_sessions WHERE user_id = '{u['uid']}'")
            self.occ("user:setting", u["uid"], "settings", "email", u["email"])
            token = self.occ("user:auth-tokens:add", "--name=Phone", u["uid"]).strip().splitlines()[-1]
            c = Client(self.base, u["uid"], token)
            c.request("GET", "/ocs/v2.php/cloud/user?format=json", ok=(200,))
            c.put_file("sso.txt", b"from sso\n", T0 + 1)
            self.expected["users"][u["uid"]] = {
                "password": None, "sub": u["sub"],
                "app_passwords": [token], "display_name": u["display_name"], "email": u["email"],
                "sha256": {"sso.txt": hashlib.sha256(b"from sso\n").hexdigest()}, **c.account()}

    def sql(self, stmt: str):
        # Through Nextcloud's own connection, so it works on every database.
        subprocess.run(["docker", "exec", "-u", "www-data", self.container, "php", "-r",
                        "require '/var/www/html/lib/base.php';"
                        " \\OCP\\Server::get(\\OCP\\IDBConnection::class)->executeStatement($argv[1]);",
                        stmt], check=True)

    def tags(self):
        """The instance's tags; two of one name, which Nextcloud allows when
        their kind differs (its own API refuses it by now)."""
        self.occ("tag:add", "Wichtig 📌", "public")
        self.occ("tag:add", "Hidden", "invisible")
        self.sql("UPDATE oc_systemtag SET color = 'ff7a66' WHERE name = 'Wichtig 📌'")
        self.sql("INSERT INTO oc_systemtag (name, visibility, editable) VALUES ('Wichtig 📌', 1, 0)")
        # Only this group may assign the second one; it gets another name in Enoiko.
        self.sql("INSERT INTO oc_systemtag_group (systemtagid, gid) SELECT id, 'Büro 2. OG' FROM oc_systemtag"
                 " WHERE name = 'Wichtig 📌' AND editable = 0")

    def php(self, code: str, *args: str) -> str:
        """Run PHP inside Nextcloud, for what neither occ nor an API offers."""
        r = subprocess.run(["docker", "exec", "-u", "www-data", self.container, "php", "-r",
                            "require '/var/www/html/lib/base.php'; \\OC_App::loadApps();" + code, *args],
                           capture_output=True, text=True)
        if r.returncode:
            raise SystemExit(f"php: {r.stdout}{r.stderr}")
        return r.stdout

    def oauth_code(self, u: dict, client_id: str) -> str:
        """The browser's part: sign in, consent, be sent back with a code."""
        class Stay(urllib.request.HTTPRedirectHandler):
            def redirect_request(self, *_):
                return None

        browser = urllib.request.build_opener(
            Stay, urllib.request.HTTPCookieProcessor(http.cookiejar.CookieJar()))

        def go(url, **form):
            data = urllib.parse.urlencode(form).encode() if form else None
            try:
                with browser.open(urllib.request.Request(url, data, {"Origin": self.base})) as r:
                    return r.read().decode(), None
            except urllib.error.HTTPError as e:
                if e.code != 303:
                    raise
                return "", e.headers["Location"]

        def token():
            return json.loads(go(f"{self.base}/csrftoken")[0])["token"]

        go(f"{self.base}/login")
        go(f"{self.base}/login", user=u["uid"], password=u["password"], requesttoken=token(),
           timezone="UTC", timezone_offset="0")
        _, page = go(f"{self.base}/apps/oauth2/authorize?response_type=code&state=s&client_id={client_id}")
        state = json.loads(base64.b64decode(re.search(
            r'initial-state-core-loginFlowAuth" value="([^"]+)"', go(page)[0]).group(1)))["stateToken"]
        go(f"{self.base}/login/flow/grant?stateToken={state}&clientIdentifier={client_id}")
        _, landed = go(f"{self.base}/login/flow", stateToken=state, clientIdentifier=client_id,
                       requesttoken=token())
        return urllib.parse.parse_qs(urllib.parse.urlparse(landed).query)["code"][0]

    def oauth(self):
        """An integration that Alice, Carol and bob let in."""
        c = json.loads(self.occ("oauth2:add-client", "Integration", "http://localhost:9999/cb",
                                "--output=json"))
        client = self.expected["oauth_client"] = {"id": c["clientId"], "secret": c["clientSecret"]}
        for u in ACCOUNTS[:3]:
            code = self.oauth_code(u, client["id"])
            if u["uid"] == "bob":  # the client never came for it
                self.sql("UPDATE oc_oauth2_access_tokens SET code_created_at = 1700000000 WHERE token_count = 0")
                continue
            status, tokens = oauth_token(self.base, client, grant_type="authorization_code", code=code)
            if status != 200:
                raise SystemExit(f"oauth2 token: {status} {tokens}")
            self.expected["users"][u["uid"]]["oauth"] = tokens
        # A token lives for an hour. Alice's ran out long ago, as after a
        # quiet month; Carol's has to outlive the kept test data.
        for uid, expires in (("Alice", 1_700_000_000), ("Carol.Smith", 2_100_000_000)):
            self.sql(f"UPDATE oc_authtoken SET expires = {expires} WHERE uid = '{uid}' AND expires IS NOT NULL")

    def share_settings(self):
        """The administrator's rules for sharing, last: they bind from then
        on. Set the way the settings page does; Nextcloud keeps the second
        as `1`, the others as they are."""
        gid = "Außer Haus"  # no valid Enoiko group name
        self.occ("group:add", gid)
        self.occ("group:adduser", gid, "Carol.Smith")
        admin = Client(self.base, "admin", "CompatAdmin1!")
        for key, value in (("shareapi_default_internal_expire_date", "no"), ("shareapi_default_expire_date", "yes"),
                           ("shareapi_expire_after_n_days", "20"), ("link_defaultExpDays", "20"),
                           ("shareapi_exclude_groups", "yes"),
                           ("shareapi_exclude_groups_list", json.dumps([gid]))):
            admin.request("POST", f"/ocs/v2.php/apps/provisioning_api/api/v1/config/apps/core/{key}", ok=(200,),
                          body=urllib.parse.urlencode({"value": value}).encode(),
                          headers={"Content-Type": "application/x-www-form-urlencoded"})

    def theming(self):
        """The administrator's own name, colours, logo and background."""
        for key, value in (("name", "Cloud of <b>Müller</b>"), ("slogan", "Alles an einem Ort"),
                           ("url", "https://example.org/start"), ("primary_color", "#FF8800"),
                           # Enoiko takes web addresses only; the rest comes over.
                           ("privacyUrl", "ask Alice")):
            self.occ("theming:config", key, value)
        logo = '<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><circle r="4"/></svg>'
        for kind, data in (("logo", logo.encode()), ("background", (FIXTURES / "green-image.png").read_bytes())):
            path = f"/tmp/{kind}"
            subprocess.run(["docker", "exec", "-i", "-u", "www-data", self.container, "sh", "-c", f"cat > {path}"],
                           input=data, check=True)
            self.occ("theming:config", kind, path)
        time.sleep(5)  # the web server caches settings occ changed
        self.expected["theming"] = theming(self.base)

    def second_factors(self):
        """Last: from here on the password alone no longer signs in."""
        enrol = ("$u = \\OCP\\Server::get(\\OCP\\IUserManager::class)->get($argv[1]);"
                 "$t = \\OCP\\Server::get(\\OCA\\TwoFactorTOTP\\Service\\ITotp::class);")
        # Bob scanned the code and stopped there.
        self.php(enrol + "$t->createSecret($u);", "bob")
        secret = self.php(enrol + "echo $t->createSecret($u);", "Alice").strip()
        on = self.php(enrol + "var_dump($t->enable($u, $argv[2]));", "Alice", totp(secret))
        codes = json.loads(self.php(
            enrol + "$b = \\OCP\\Server::get(\\OCA\\TwoFactorBackupCodes\\Service\\BackupCodeStorage::class);"
            "$c = $b->createCodes($u); if (!$b->validateCode($u, $c[0])) { exit(1); } echo json_encode($c);",
            "Alice"))
        if "true" not in on:
            raise SystemExit(f"enabling TOTP: {on}")
        self.expected["users"]["Alice"]["totp"] = {"secret": secret, "used": codes[0], "codes": codes[1:]}

    def statuses(self):
        """Alice's own words, bob's from Nextcloud's list, nothing for the rest."""
        for uid, change in {"Alice": {"statusType": "dnd", "message": "Zurück im Januar"},
                            "bob": {"messageId": "vacationing"}, "Carol.Smith": {}}.items():
            u = self.expected["users"][uid]
            u["status"] = Client(self.base, uid, u["app_passwords"][0]).status(**change)

    def events(self):
        """Entries for the activity stream, one of each kind, on items that
        are gone afterwards: nothing else the accounts have changes."""
        users = self.expected["users"]
        alice, bob = (Client(self.base, u, users[u]["app_passwords"][0]) for u in ("Alice", "bob"))

        def move(c, old, new):
            c.request("MOVE", f"{c.files}/{q(old)}", ok=(201,),
                      headers={"Destination": f"{self.base}{c.files}/{q(new)}"})

        def share(c, path, **kw):
            _, body = c.request("POST", "/ocs/v2.php/apps/files_sharing/api/v1/shares?format=json", ok=(200,),
                                body=urllib.parse.urlencode({"path": path, **kw}).encode(),
                                headers={"Content-Type": "application/x-www-form-urlencoded"})
            return json.loads(body)["ocs"]["data"]

        def unshare(c, *made):
            for s in made:
                c.request("DELETE", f"/ocs/v2.php/apps/files_sharing/api/v1/shares/{s['id']}", ok=(200,))

        alice.mkdirs("Stream é/sub")
        alice.put_file("Stream é/a.txt", b"1", 1_700_000_000)
        with_bob = share(alice, "/Stream é", shareType=0, shareWith="bob", permissions=31)
        bob.put_file("Stream é/a.txt", b"22", 1_700_000_100)
        bob.put_file("Stream é/b.txt", b"2", 1_700_000_100)
        move(bob, "Stream é/b.txt", "Stream é/c.txt")
        move(bob, "Stream é/c.txt", "Stream é/sub/c.txt")
        move(bob, "Stream é/sub/c.txt", "Stream é/d.txt")
        move(alice, "Stream é/sub", "Stream é/sub 2")
        alice.favorite("Stream é/a.txt")
        bob.delete_file("Stream é/d.txt")
        d = next(t for t in alice.trash() if t["name"] == "d.txt")
        alice.request("MOVE", f"/remote.php/dav/trashbin/Alice/trash/{q(d['segment'])}", ok=(201,),
                      headers={"Destination": f"{self.base}/remote.php/dav/trashbin/Alice/restore/d.txt"})
        drop = share(alice, "/Stream é", shareType=3, permissions=4)
        urllib.request.urlopen(urllib.request.Request(
            f"{self.base}/public.php/dav/files/{drop['token']}/visitor.txt", data=b"v", method="PUT")).read()
        # Bob passes them on, which their owner reads about, too.
        passed_on = [share(bob, "/Stream é/a.txt", shareType=3),
                     share(bob, "/Stream é/a.txt", shareType=4, shareWith="friend@example.org"),
                     share(bob, "/Stream é/sub 2", shareType=0, shareWith="Carol.Smith", permissions=1)]
        unshare(bob, *passed_on[:2])
        unshare(alice, drop, share(alice, "/Stream é/a.txt", shareType=4, shareWith="friend@example.org"),
                with_bob)
        alice.delete_file("Stream é")
        alice.purge("Stream é", "d.txt")
        bob.purge("d.txt")
        # This one is still there: Alice reads of it only once bob is, too.
        unshare(bob, share(bob, "/Documents/plan.md", shareType=0, shareWith="Alice", permissions=1))

    def value(self, query: str) -> str:
        return self.php("echo \\OCP\\Server::get(\\OCP\\IDBConnection::class)"
                        "->executeQuery($argv[1])->fetchOne();", query).strip()

    def shares(self):
        """Cross-account state, imported by the separate last step."""
        users = self.expected["users"]
        alice, bob = (Client(self.base, u, users[u]["app_passwords"][0]) for u in ("Alice", "bob"))
        # The second id is no valid Enoiko group name.
        for group, members in {"family": ["bob", "Carol.Smith"], "Büro 2. OG": ["Alice", "bob"]}.items():
            self.occ("group:add", group)
            for m in members:
                self.occ("group:adduser", group, m)

        def share(path, by=alice, **kw):
            data = urllib.parse.urlencode({"path": path, **kw}).encode()
            _, body = by.request("POST", "/ocs/v2.php/apps/files_sharing/api/v1/shares?format=json",
                                    body=data, ok=(200,),
                                    headers={"Content-Type": "application/x-www-form-urlencoded"})
            d = json.loads(body)["ocs"]["data"]
            self.expected["shares"].append({"path": path, "by": by.uid, "type": d["share_type"], "id": d["id"],
                                            "fileid": d["file_source"],
                                            "with": d.get("share_with"), "token": d.get("token"),
                                            "permissions": d["permissions"], "label": d.get("label"),
                                            "password": kw.get("password")})
            return d

        share("/Documents", shareType=0, shareWith="bob", permissions=1, note="The plan is in here")
        share("/Photos", shareType=1, shareWith="family", permissions=15)
        share("/archive.zip", shareType=3)
        share("/Music", shareType=3, password="LinkSecret1!", label="For the band",
              expireDate="2099-12-31", permissions=31)
        # One mail to two people. The database has the second in the attributes.
        both = [{"scope": "shareWith", "key": "emails", "value": ["erin@example.com", "frank@example.com"]}]
        mailed = share("/Documents/letter.odt", shareType=4, shareWith="erin@example.com", attributes=json.dumps(both))
        self.expected["mailed"] = [mailed["share_with"], json.loads(mailed["attributes"])[0]["value"]]
        # Editable for bob, who passes it on to Carol.
        share("/Empty folder", shareType=0, shareWith="bob", permissions=31)
        # He has a folder of that name; Nextcloud renames the shared one.
        # And wants to be reminded of a folder of hers.
        documents = next(f["fileid"] for p, f in bob.tree().items() if p.startswith("Documents ("))
        self.expected["shared_reminder"] = [documents, bob.reminder(documents, "2097-03-04T05:06:07+00:00")]
        # Her folder and a file in it are favourites of his.
        for path in (p for p in bob.tree() if re.fullmatch(r"Documents \(\d\)(/plan\.md)?", p)):
            bob.favorite(path)
        self.expected["shared_favorites"] = [p for p in bob.favorites() if p.startswith("Documents (")]
        # He lets her into an album, and she adds a photo. Only so does an
        # album hold files of others: Nextcloud refuses those shared with him.
        bob.share_album("Family", (0, "Alice"), (1, "family"), (3, ""))
        alice.request("COPY", f"{alice.files}/Photos/2020/exif.jpg", ok=(201,), headers={
            "Destination": f"{self.base}/remote.php/dav/photos/Alice/sharedalbums/Family%20%28bob%29/exif.jpg"})
        carol = Client(self.base, "Carol.Smith", users["Carol.Smith"]["app_passwords"][0])
        self.expected["shared_albums"] = {
            "bob": bob.albums()["Family"], "Alice": alice.albums("sharedalbums"),
            "Carol.Smith": carol.albums("sharedalbums")}
        renamed = next(p for p in bob.tree() if p.startswith("Empty folder ("))
        # Comments on her files, his among them; she has not read his last one.
        plan = users["Alice"]["tree"]["Documents/plan.md"]["fileid"]
        for who, on, text in ((bob, plan, "Passt das so?"), (alice, plan, "Ja, @bob 👍 <gut>"),
                              (bob, plan, "Danke"), (alice, documents, "On a folder")):
            who.comment(on, text)
            time.sleep(1.1)  # dates have whole seconds
        self.expected["comments"] = {on: {c.uid: c.comments(on) for c in (alice, bob)}
                                     for on in (plan, documents)}
        share(f"/{renamed}", by=bob, shareType=0, shareWith="Carol.Smith", permissions=17)
        # Carol removes the group's folder from her tree.
        carol.delete_file(next(p for p in carol.tree() if p.startswith("Photos (")))
        # Visitors may only upload: must not become a link that shows it.
        share("/dup", shareType=3, permissions=4)
        # Looking without downloading; Enoiko's page for links cannot do that.
        look = json.dumps([{"scope": "permissions", "key": "download", "value": False}])
        share("/a", shareType=0, shareWith="bob", permissions=1, attributes=look)
        share("/a", shareType=3, attributes=look)
        # Three downloads, one of them used.
        limited = share("/Documents/plan.md", shareType=3, note="Please read")["token"]
        alice.request("PUT", f"/ocs/v2.php/apps/files_downloadlimit/api/v1/{limited}/limit",
                      body=b'{"limit": 3}', headers={"Content-Type": "application/json"}, ok=(200,))
        urllib.request.urlopen(f"{self.base}/index.php/s/{limited}/download").read()
        # Bob locks a film of hers. That gives it another ETag.
        film = "Photos/clip.mp4"
        path = next(p for p in bob.tree() if p.startswith("Photos (") and p.endswith("clip.mp4"))
        self.expected["shared_lock"] = [film, bob.lock(path, users["Alice"]["tree"][film]["fileid"])]
        users["Alice"]["tree"][film]["etag"] = alice.tree()[film]["etag"]
        # Alice's work calendar for bob, read-write.
        alice.request("POST", "/remote.php/dav/calendars/Alice/work/", ok=(200, 204), body=(
            '<?xml version="1.0"?><o:share xmlns:d="DAV:" xmlns:o="http://owncloud.org/ns">'
            "<o:set><d:href>principal:principals/users/bob</d:href><o:read-write/></o:set></o:share>"
        ).encode(), headers={"Content-Type": "application/xml"})
        # And for everybody who has the link.
        alice.request("POST", "/remote.php/dav/calendars/Alice/work/", ok=(202,), body=(
            b'<cs:publish-calendar xmlns:cs="http://calendarserver.org/ns/"/>'),
            headers={"Content-Type": "application/xml"})
        self.expected["public_calendar"] = self.value("SELECT publicuri FROM oc_dav_shares WHERE access = 4")
        # Tokens Nextcloud mailed when Alice invited to her party.
        self.expected["invitations"] = {who: self.value(
            f"SELECT token FROM oc_calendar_invitations WHERE attendee = 'mailto:{who}@example.net'")
            for who in ("guest", "other")}
        # What he sets on it is for him alone.
        bob.arrange("work_shared_by_Alice", hidden="", order="5", free="")
        self.expected["shared_calendar"] = bob.collections(
            "/remote.php/dav/calendars/bob", "calendar")["work_shared_by_Alice"]
        # Her address book for a group, read-only.
        alice.request("POST", "/remote.php/dav/addressbooks/users/Alice/contacts/", ok=(200, 204), body=(
            '<?xml version="1.0"?><o:share xmlns:d="DAV:" xmlns:o="http://owncloud.org/ns">'
            "<o:set><d:href>principal:principals/groups/family</d:href></o:set></o:share>"
        ).encode(), headers={"Content-Type": "application/xml"})
        self.federated()

    def federated(self):
        """Shares with another server, as Nextcloud keeps them: measured with
        a stand-in peer (nc-compat's test_federation_*.py). Nobody has to
        answer then while this one is prepared."""
        plan = self.expected["users"]["Alice"]["tree"]["Documents/plan.md"]["fileid"]
        out = []
        for n, who in enumerate(("carla", "dora")):
            self.sql("INSERT INTO oc_share (share_type, share_with, uid_owner, uid_initiator, item_type, item_source,"
                     " file_source, file_target, permissions, stime, accepted, token) VALUES"
                     f" (6, '{who}@{PEER}', 'Alice', 'Alice', 'file', '{plan}', {plan}, '', 19, 1700000000, 0,"
                     f" 'federated{n}token')")
            number = self.php("echo \\OCP\\Server::get(\\OCP\\IDBConnection::class)->executeQuery("
                              "\"SELECT id FROM oc_share WHERE token = 'federated{}token'\")->fetchOne();".format(n))
            out.append({"with": f"{who}@{PEER}", "id": number.strip(), "token": f"federated{n}token"})
        for n, (name, mount, accepted) in enumerate((
                ("/Afar", "/From afar", 1), ("/Later", "{{TemporaryMountPointName#/Later}}", 0))):
            self.sql("INSERT INTO oc_share_external (id, parent, share_type, remote, remote_id, name, owner, `user`,"
                     " mountpoint, mountpoint_hash, accepted, refresh_token) VALUES"
                     f" ({7000 + n}, -1, 0, '{PEER}/', '{40 + n}', '{name}', 'Carla Remote', 'gina', '{mount}',"
                     f" '{hashlib.md5(mount.encode()).hexdigest()}', {accepted}, 'remote{n}secret')")
        # Passed on, as two real Nextclouds keep it. Alice's file, which
        # Carla's server asked to be shared on; and what came from there, which
        # gina passed on: a share of the mount's root, owned by an account there.
        root = 990_001
        self.sql("INSERT INTO oc_mounts (storage_id, root_id, user_id, mount_point, mount_point_hash) VALUES"
                 f" (990, {root}, 'gina', '/gina/files/From afar/', '{hashlib.md5(b'/gina/files/From afar/').hexdigest()}')")
        self.sql("INSERT INTO oc_filecache (fileid, storage, path, path_hash, parent, name) VALUES"
                 f" ({root + 1}, 990, 'hello.txt', '{hashlib.md5(b'hello.txt').hexdigest()}', {root}, 'hello.txt')")
        self.sql("INSERT INTO oc_vcategory (uid, type, category) VALUES ('gina', 'files', '_$!<Favorite>!$_')")
        self.sql(f"INSERT INTO oc_vcategory_to_object (objid, categoryid, type) SELECT {root + 1}, id, 'files'"
                 " FROM oc_vcategory WHERE uid = 'gina' AND category = '_$!<Favorite>!$_'")
        passed = {}
        for n, (who, owner, by, source, kind) in enumerate((
                ("erik", "Alice", f"carla@{PEER}", plan, "file"), ("fritz", "Alice", f"carla@{PEER}", plan, "file"),
                ("henry", f"Carla@{PEER}", "gina", root, "folder"), ("ida", f"Carla@{PEER}", "gina", root, "folder"))):
            token = f"passedon{n}token"
            self.sql("INSERT INTO oc_share (share_type, share_with, uid_owner, uid_initiator, item_type, item_source,"
                     " file_source, file_target, permissions, stime, accepted, token) VALUES"
                     f" (6, '{who}@{PEER}', '{owner}', '{by}', '{kind}', '{source}', {source}, '', 19, 1700000000, 0,"
                     f" '{token}')")
            self.sql("INSERT INTO oc_federated_reshares (share_id, remote_id)"
                     f" SELECT id, '{70 + n}' FROM oc_share WHERE token = '{token}'")
            number = self.php("echo \\OCP\\Server::get(\\OCP\\IDBConnection::class)->executeQuery("
                              f"\"SELECT id FROM oc_share WHERE token = '{token}'\")->fetchOne();")
            passed[who] = {"with": f"{who}@{PEER}", "id": number.strip(), "there": str(70 + n), "token": token}
        self.expected["federated"] = {"peer": PEER, "sent": out, "passed_on": passed}

    def tag_rules(self):
        """Rules that tag files: one per kind of condition, some of a user's
        own, and one with a tag that is deleted. Each is about files named
        after it, so uploading those shows which of them work."""
        admin = Client(self.base, "admin", "CompatAdmin1!")
        users = self.expected["users"]
        self.occ("tag:add", "Short-lived", "public")
        tags = {(t[1], t[3]): t[0] for t in admin._tags("/remote.php/dav/systemtags/")}
        important, hidden = tags["Wichtig 📌", "true"], next(i for (n, _), i in tags.items() if n == "Hidden")
        short, alices, bobs = (tags[n, "true"] for n in ("Short-lived", "von Alice", "von bob"))

        def rule(name, *checks, by=admin, tags=(important,), command=None, events=()):
            checks = (("FileName", "matches", f"/^{name}/i"), *checks)
            by.request("POST", "/ocs/v2.php/apps/workflowengine/api/v1/workflows/"
                       f"{'global' if by is admin else 'user'}?format=json", ok=(200,),
                       headers={"Content-Type": "application/json"}, body=json.dumps({
                           "class": "OCA\\WorkflowScript\\Operation" if command else
                                    "OCA\\FilesAutomatedTagging\\Operation", "name": f"about {name}",
                           "checks": [{"class": f"OCA\\WorkflowEngine\\Check\\{c}", "operator": o, "value": v}
                                      for c, o, v in checks],
                           "operation": command or ",".join(tags), "events": list(events),
                           "entity": "OCA\\WorkflowEngine\\Entity\\File"}).encode())

        rule("r-name", tags=(important, hidden))
        rule("r-mime", ("FileMimeType", "is", "text/plain"))
        rule("r-size", ("FileSize", "less", "5 MB"))
        rule("r-tag", ("FileSystemTags", "!is", important))
        rule("r-has-tag", ("FileSystemTags", "is", important))
        rule("r-time", ("RequestTime", "in", '["00:00 Europe/Berlin","23:59 Europe/Berlin"]'))
        rule("r-url", ("RequestURL", "is", "webdav"))
        rule("r-agent", ("RequestUserAgent", "matches", "/^python/i"))
        rule("r-android", ("RequestUserAgent", "is", "android"))
        rule("r-address", ("RequestRemoteAddress", "!matchesIPv4", "192.0.2.0/24"))
        rule("r-admin", ("UserGroupMembership", "is", "admin"))
        rule("r-office", ("UserGroupMembership", "is", "Büro 2. OG"))
        rule("r-not-family", ("UserGroupMembership", "!is", "family"))
        rule("r-deleted", tags=(important, short))
        rule("r-gone-tag", ("FileSystemTags", "is", short))
        alice, bob = (Client(self.base, u, users[u]["password"]) for u in ("Alice", "bob"))
        rule("r-alice", by=alice, tags=(alices,))
        rule("r-bob", ("UserGroupMembership", "is", "family"), by=bob, tags=(bobs,))
        # Its command writes where verify.py looks. Nextcloud runs it only from
        # its background jobs, which nothing starts here.
        self.expected["script"] = {"command": "cp %f /tmp/nc-import-script.txt && echo %a:%n >> /tmp/nc-import-script.txt",
                                   "events": ["\\OCP\\Files::postCreate"]}
        rule("r-script", **self.expected["script"])
        self.occ("tag:delete", short)

        names = [f"r-{n}.txt" for n in ("name", "mime", "size", "tag", "has-tag", "time", "url", "agent",
                                        "android", "address", "admin", "office", "not-family", "deleted",
                                        "gone-tag", "alice", "bob")]
        self.expected["tag_rules"] = {
            u: Client(self.base, u, users[u]["app_passwords"][0]).tagged_by_rule(names)
            for u in ("Alice", "bob")}


    def speak_german(self, uid: str):
        """Formal German: `de_DE` says "Sie" where `de` says "du"."""
        want = self.expected["users"][uid]
        Client(self.base, uid, want["password"]).request(
            "PUT", f"/ocs/v2.php/cloud/users/{uid}", ok=(200,), headers={"Content-Type": "application/json"},
            body=json.dumps({"key": "language", "value": "de_DE"}).encode())
        want["language"] = "de_DE"
        now = Client(self.base, uid, want["app_passwords"][0]).account()
        for kind in ("calendars", "addressbooks"):
            for uri, c in want[kind].items():
                c["name"] = now[kind][uri]["name"]


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--base-url", required=True)
    ap.add_argument("--container", required=True)
    # SQLite has one writer; Nextcloud answers 500 when two requests collide.
    ap.add_argument("--workers", type=int, default=4)
    ap.add_argument("--out", required=True)
    a = ap.parse_args()
    s = Seeder(a.base_url, a.container)
    for u in ACCOUNTS:  # one at a time: parallel user:add calls collide in Nextcloud
        s.create(u)
    s.tags()
    with ThreadPoolExecutor(a.workers) as pool:
        active = [u for u in ACCOUNTS if u["uid"] != "eve space"]
        for u, got in zip(active, pool.map(s.fill, active)):
            s.expected["users"][u["uid"]] = got
    s.oidc_accounts()
    s.speak_german("bob")
    s.statuses()
    s.events()
    s.shares()
    s.tag_rules()
    s.oauth()
    s.theming()
    s.share_settings()
    s.second_factors()
    for u in ACCOUNTS:
        if u.get("disabled"):
            s.occ("user:disable", u["uid"])
            s.expected["users"][u["uid"]]["disabled"] = True
    for uid, u in s.expected["users"].items():
        if u.get("app_passwords") and not u.get("disabled"):
            c = Client(a.base_url, uid, u["app_passwords"][0])
            u["activities"] = c.activities()
            # Signing in to the web page sets the time zone.
            u["profile"] = c.profile()
            u["recent_contacts"] = c.recent_contacts()
    Path(a.out).write_text(json.dumps(s.expected, indent=1, ensure_ascii=False))
    print(f"[nc-import seed] {len(s.expected['users'])} accounts → {a.out}")


if __name__ == "__main__":
    main()
