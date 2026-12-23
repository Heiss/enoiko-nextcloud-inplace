#!/usr/bin/env python3
"""Import the seeded Nextcloud account by account and compare what clients
read from Enoiko with what they read from Nextcloud (`seed.py --out`).

Runs every check and reports all failures; exit 1 if there is one.
Standard library only.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import json
import os
import re
import shlex
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from datetime import date, timedelta
from email.utils import parsedate_to_datetime
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from client import Client, oauth_token, q, theming, totp  # noqa: E402
from idp import Idp, browse  # noqa: E402
from peer import FILE, Peer  # noqa: E402

CLI = os.environ["NC_IMPORT_CLI"]
# The rehearsal runs it next to a live Nextcloud, in a container.
IMPORTER = shlex.split(os.environ.get("NC_IMPORT_RUN") or CLI)
SOURCE = Path(os.environ["NC_IMPORT_SOURCE"])
FAILED: list[str] = []


def check(ok: bool, what: str, detail: str = ""):
    if not ok:
        FAILED.append(what)
        print(f"  FAIL {what}" + (f"\n       {detail[:1500]}" if detail else ""))


def same(got, want, what: str):
    ok = got == want
    # Of two dicts only what differs, at every level.
    while not ok and isinstance(got, dict) and isinstance(want, dict):
        keys = [k for k in {**got, **want} if got.get(k, "(none)") != want.get(k, "(none)")]
        if len(keys) != 1:
            got, want = ({k: d.get(k, "(none)") for k in keys} for d in (got, want))
            break
        what += f": {keys[0]}"
        got, want = got.get(keys[0], "(none)"), want.get(keys[0], "(none)")
    check(ok, what, f"got  {got!r}\n       want {want!r}")


def cli(*args: str, env: dict | None = None) -> tuple[int, str]:
    r = subprocess.run([*IMPORTER, "nextcloud", *args], capture_output=True, text=True,
                       env={**os.environ, "RUST_LOG": "error", **(env or {})})
    return r.returncode, r.stdout + r.stderr


FROM = ["--config", str(SOURCE / "config/config.php"), "--data-dir", str(SOURCE / "data")]


def imports(*args: str) -> tuple[int, str]:
    code, out = cli("import", *FROM, *args)
    print("    " + out.strip().replace("\n", "\n    "))
    return code, out


def take_away(uid: str, fileid: str):
    """Remove the content of an account's archive.zip; returns the way back."""
    bucket = os.environ.get("OBJECTSTORE_S3_BUCKET")
    if not bucket:
        file, away = SOURCE / f"data/{uid}/files/archive.zip", SOURCE / "data/taken.away"
        file.rename(away)
        return lambda: away.rename(file)
    e = {k: os.environ[f"OBJECTSTORE_S3_{k}"] for k in ("HOST", "PORT", "KEY", "SECRET", "REGION")}
    kept = SOURCE / "taken.away"

    def curl(*args: str):
        subprocess.run(["curl", "-sSf", "--aws-sigv4", f"aws:amz:{e['REGION']}:s3", "--user",
                        f"{e['KEY']}:{e['SECRET']}", *args,
                        f"http://{e['HOST']}:{e['PORT']}/{bucket}/urn%3Aoid%3A{fileid}"], check=True)

    curl("-o", str(kept))
    curl("-X", "DELETE")
    return lambda: curl("-T", str(kept))


class Server:
    """The Enoiko under test. Imports run while it is up, as in real life."""

    def __init__(self, base: str, config: str):
        self.base, self.config, self.process = base, config, None

    def start(self):
        with open(os.environ["NC_IMPORT_SERVER_LOG"], "ab") as log:
            # Not for the importer: its report says when this is missing.
            self.process = subprocess.Popen([CLI, "--config", self.config], stdout=log, stderr=log,
                                            start_new_session=True, env={
                                                **os.environ, "ENOIKO_NEXTCLOUD_ALLOW_LOCAL_REMOTE_SERVERS": "true"})
        for _ in range(180):
            if self.process.poll() is not None:
                raise SystemExit("enoiko exited during startup")
            try:
                urllib.request.urlopen(f"{self.base}/ready", timeout=5).close()
                return
            except OSError:
                time.sleep(0.5)
        raise SystemExit("enoiko not ready within 90s")

    def stop(self):
        self.process.terminate()
        self.process.wait(30)


def sql(stmt: str) -> str:
    r = subprocess.run([*shlex.split(os.environ["NC_IMPORT_PSQL"]), "-v", "ON_ERROR_STOP=1", "-qtA"],
                       input=stmt, capture_output=True, text=True)
    if r.returncode:
        raise SystemExit(f"psql: {r.stderr}")
    return r.stdout.strip()


def login(base: str, user: str, password: str, code: str | None = None) -> int | str:
    """Status, or the error type when a second factor is missing or wrong."""
    req = urllib.request.Request(f"{base}/api/auth/login", method="POST",
                                 data=json.dumps({"username": user, "password": password,
                                                  **({"totp_code": code} if code else {})}).encode(),
                                 headers={"Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(req, timeout=60) as r:
            return r.status
    except urllib.error.HTTPError as e:
        kind = json.loads(e.read() or b"{}").get("error_type", "")
        return kind if kind.startswith("Totp") else e.code


def second_factor(base: str, uid: str, want: dict):
    """The authenticator app and the printed codes go on working. Every code
    works once, so this runs once per import."""
    pw, t = want["password"], want["totp"]
    same(login(base, uid, pw, "000000"), "TotpInvalid", f"{uid}: a wrong code is refused")
    # In the second try the step may have changed between here and there.
    check(200 in (login(base, uid, pw, totp(t["secret"], i)) for i in (0, 1)),
          f"{uid}: the authenticator's code signs in")
    same(login(base, uid, pw, t["used"]), "TotpInvalid", f"{uid}: a backup code used in Nextcloud stays used")
    same([login(base, uid, pw, t["codes"][0]) for _ in range(2)], [200, "TotpInvalid"],
         f"{uid}: a backup code works, once")


def oauth(base: str, uid: str, want: dict, client: dict, live: bool):
    """The integration refreshes with what Nextcloud gave it."""
    def bearer(token):
        req = urllib.request.Request(f"{base}/ocs/v2.php/cloud/user?format=json", headers={
            "Authorization": f"Bearer {token}", "OCS-APIRequest": "true"})
        try:
            with urllib.request.urlopen(req, timeout=60) as r:
                return json.loads(r.read())["ocs"]["data"]["id"]
        except urllib.error.HTTPError as e:
            return e.code

    old = want["oauth"]
    same(bearer(old["access_token"]), uid if live else 401, f"{uid}: OAuth2 access token from Nextcloud")
    if not live:
        s, _ = Client(base, uid, old["access_token"]).request("GET", "/ocs/v2.php/cloud/user")
        same(s, 401, f"{uid}: an expired OAuth2 token is no password either")
    form = {"grant_type": "refresh_token", "refresh_token": old["refresh_token"]}
    same(oauth_token(base, {**client, "secret": "wrong"}, **form), (400, {"error": "invalid_client"}),
         f"{uid}: OAuth2 refresh with a wrong client secret")
    s, new = oauth_token(base, client, **form)
    same((s, new.get("user_id")), (200, uid), f"{uid}: OAuth2 refresh")
    same(bearer(new.get("access_token")), uid, f"{uid}: refreshed OAuth2 token")
    same((bearer(old["access_token"]), oauth_token(base, client, **form)[0]), (401, 400),
         f"{uid}: the tokens from Nextcloud are used up")


def lines(ics: str) -> list[str]:
    """Property lines, unfolded, without what a server may add itself."""
    text = re.sub(r"\r?\n[ \t]", "", ics)
    return sorted(ln for ln in text.splitlines() if ln and not ln.startswith(("DTSTAMP", "REV:", "PRODID:")))


def compare(base: str, uid: str, want: dict):
    """One imported account, seen through the client it already had."""
    print(f"  comparing {uid}")
    c = Client(base, uid, want["app_passwords"][0])
    status, body = c.request("GET", "/ocs/v2.php/cloud/user?format=json")
    same(status, 200, f"{uid}: the old app password still signs in")
    if status != 200:
        return
    data = json.loads(body)["ocs"]["data"]
    same(data["id"], uid, f"{uid}: uid keeps its spelling")
    same(data.get("display-name"), want["display_name"], f"{uid}: display name")
    for i, token in enumerate(want["app_passwords"][1:]):
        s, _ = Client(base, uid, token).request("GET", "/ocs/v2.php/cloud/user?format=json")
        same(s, 200, f"{uid}: app password {i + 2} signs in")
    s, _ = Client(base, uid, "x" * 72).request("GET", "/ocs/v2.php/cloud/user?format=json")
    same(s, 401, f"{uid}: a wrong app password is refused")
    if want["password"]:
        same(login(base, uid, want["password"]), "TotpRequired" if want.get("totp") else 200,
             f"{uid}: the login password still works")
        check(login(base, uid, "Wrong" + want["password"]) in (401, 403), f"{uid}: a wrong password is refused")

    # ── files: the same tree, ids, dates, sizes ──────────────────────────
    # What another server shares is not Nextcloud's to list: see federated().
    got = {p: f for p, f in c.tree().items() if p.split("/")[0] != "From afar"}
    same([sorted(got.keys() - want["tree"].keys()), sorted(want["tree"].keys() - got.keys())], [[], []],
         f"{uid}: same paths (too many, missing)")
    for path, w in want["tree"].items():
        g = got.get(path)
        if g is None:
            continue
        g, w = ({**x, "mtime": parsedate_to_datetime(x["mtime"]).timestamp()} for x in (g, w))
        keys = ["dir", "fileid", "id", "favorite"] + ([] if w["dir"] else ["mtime", "size", "etag"])
        for k in keys:
            same(g[k], w[k], f"{uid}: {path or '(root)'}: {k}")
        # Folder dates move when Enoiko touches the folder; the import alone
        # must not have changed them. The root's is the account's activity.
        if w["dir"] and path:
            same(g["mtime"], w["mtime"], f"{uid}: {path}: folder mtime")
    for path, digest in want["sha256"].items():
        s, content = c.request("GET", f"{c.files}/{q(path)}")
        same((s, hashlib.sha256(content).hexdigest()), (200, digest), f"{uid}: {path}: content")
    # A client that asks with the ETag it remembers is not sent the file again.
    etag = want["tree"]["archive.zip"]["etag"] if "archive.zip" in want["tree"] else None
    if etag:
        s, _ = c.request("GET", f"{c.files}/archive.zip", headers={"If-None-Match": etag})
        same(s, 304, f"{uid}: the old ETag still counts")
    same(c.versions(got), want["versions"], f"{uid}: old versions, their labels and content")
    same(c.trash(), want["trash"], f"{uid}: trash")
    # A second tag of one name gets a number in Enoiko, where names are unique.
    numbered = {p: sorted([t[0] + (" (2)" if t[0] == "Wichtig 📌" and t[2] == "false" else ""), *t[1:]]
                          for t in tags) for p, tags in want.get("tags", {}).items()}
    same(c.tags(got), numbered, f"{uid}: tags")
    if numbered:
        plan = want["tree"]["Documents/plan.md"]["fileid"]
        same(sql("SELECT t.name, t.user_visible FROM inplace.nc_systemtag_objects a"
                 " JOIN inplace.nc_systemtags t ON t.id = a.tag_id"
                 " JOIN storage.nextcloud_object_ids o ON o.object_id = a.file_id"
                 f" WHERE o.id = {plan} AND NOT t.user_visible"), "Hidden|f", f"{uid}: the hidden tag stays hidden")

    for path, due in want.get("reminders", {}).items():
        same(c.reminder(want["tree"][path]["fileid"]), due, f"{uid}: reminder on {path}")
    if "dashboard" in want:
        same(c.dashboard(), want["dashboard"], f"{uid}: dashboard")
    same(c.subscriptions(), want.get("subscriptions", {}), f"{uid}: calendar subscriptions")
    if "notes_settings" in want:
        own_settings(c, data, want)
    if "status" in want:
        same(c.status(), want["status"], f"{uid}: online status")
    same(c.albums(), want.get("albums", {}), f"{uid}: photo albums")

    # ── calendars and contacts ───────────────────────────────────────────
    cals = f"/remote.php/dav/calendars/{q(uid)}"
    books = f"/remote.php/dav/addressbooks/users/{q(uid)}"
    if want["calendars"]:  # else never signed in; Enoiko makes the defaults, as Nextcloud would
        same(c.collections(cals, "calendar"), want["calendars"], f"{uid}: calendars")
        same(c.collections(books, "addressbook"), want["addressbooks"], f"{uid}: address books")
    if "recent_contacts" in want:
        same([lines(x) for x in c.recent_contacts()], [lines(x) for x in want["recent_contacts"]],
             f"{uid}: recently contacted")
    for home, colls, objects in ((cals, want["calendars"], want["objects"]),
                                 (books, want["addressbooks"], want["cards"])):
        # Nextcloud's generated collections are not imported, and are empty in
        # Enoiko: birthdays, and the system address book.
        got, wanted = ({k: v for k, v in x.items()
                        if not k.startswith(("contact_birthdays/", "z-"))}
                       for x in (c.objects(home, colls), objects))
        same(sorted(got), sorted(wanted), f"{uid}: objects in {home}")
        for key in got.keys() & wanted.keys():
            same(lines(got[key]), lines(wanted[key]), f"{uid}: {key}")


def own_settings(c: Client, user: dict, want: dict):
    uid = c.uid
    row = f"FROM auth.users WHERE username = '{uid.lower()}'"
    same(c.notes_settings(), want["notes_settings"], f"{uid}: settings of the Notes app")
    if want["notes_settings"]["notesPath"] == "Zettel":
        _, notes = c.request("GET", "/index.php/apps/notes/api/v1/notes")
        same([n["title"] for n in json.loads(notes)], ["Einkauf"], f"{uid}: notes in a folder of another name")
    same(c.profile(), want["profile"], f"{uid}: profile")
    same(user["language"], want["language"], f"{uid}: language")
    same(sql(f"SELECT ui_preferences ->> 'hide_dotfiles' {row}"), "false" if want["shows_hidden"] else "true",
         f"{uid}: hidden files")
    same(sql("SELECT string_agg(fo.name, ',' ORDER BY fo.name) FROM inplace.photo_folders pf"
             f" JOIN storage.folders fo ON fo.id = pf.folder_id WHERE pf.user_id = (SELECT id {row})"),
         "2020,Documents" if uid == "Alice" else "", f"{uid}: folders the photo page looks in")
    paper = want["paperless"]
    same(sql(f"SELECT url, token FROM inplace.nc_paperless WHERE user_id = (SELECT id {row})"),
         f"{paper['url']}|{paper['token']}" if paper else "", f"{uid}: address and token of Paperless")
    # Nextcloud draws one from the name for whoever has none.
    same(c.picture().startswith(b"\x89PNG"), want["own_picture"], f"{uid}: has a picture of their own")
    if "lock" in want:
        path, lock = want["lock"]
        same(c.lock_on(path), lock, f"{uid}: lock on {path}")
    phone = want.get("phone")
    # Pushes are signed with the key the phone and its proxy know: the public
    # half is made from the private one, so that was read right.
    same(sql("SELECT d.device_identifier, d.push_token_hash, d.proxy_server, a.label"
             " FROM inplace.nc_push_devices d JOIN auth.app_passwords a ON a.id = d.app_password_id"
             f" WHERE d.user_id = (SELECT id {row})"),
         f"{phone['deviceIdentifier']}|{hashlib.sha512(uid.encode()).hexdigest()}|https://push.example.com"
         "|Pixel 9 (Nextcloud Android)" if phone else "", f"{uid}: phone with push notifications")
    same(sql(f"SELECT public_key FROM inplace.nc_push_keys WHERE user_id = (SELECT id {row})").strip(),
         phone["publicKey"].strip() if phone else "", f"{uid}: key for push notifications")


def fetch(url: str, method="GET", body=None, headers=None) -> tuple[int, bytes, str]:
    """Without an account; follows redirects and says where they led."""
    req = urllib.request.Request(url, method=method, data=json.dumps(body).encode() if body else None,
                                 headers={"Content-Type": "application/json", **(headers or {})})
    try:
        with urllib.request.urlopen(req, timeout=60) as r:
            return r.status, r.read(), r.url
    except urllib.error.HTTPError as e:
        return e.code, e.read(), e.url


GRANTS = """SELECT COALESCE(u.username, g.name) || ' ' || r.resource_type || ' ' ||
  COALESCE(o.id::text, c.uri, b.uri) || ' ' || r.role || ' by ' || w.username
  FROM storage.role_grants r JOIN auth.users w ON w.id = r.granted_by
  LEFT JOIN auth.users u ON r.subject_type = 'user' AND u.id = r.subject_id
  LEFT JOIN auth.subject_groups g ON r.subject_type = 'group' AND g.id = r.subject_id
  LEFT JOIN storage.nextcloud_object_ids o ON o.object_id = r.resource_id
  LEFT JOIN inplace.nc_calendars c ON c.calendar_id = r.resource_id
  LEFT JOIN inplace.nc_address_books b ON b.address_book_id = r.resource_id
  WHERE r.subject_type <> 'token' AND r.role <> 'owner' ORDER BY 1"""


def comments(base: str, want: dict):
    print("  comments, and who has read them")
    for fileid, seen in want["comments"].items():
        for uid, w in seen.items():
            same(Client(base, uid, want["users"][uid]["app_passwords"][0]).comments(fileid), w,
                 f"{uid}: comments on {fileid}")


def shares(base: str, want: dict):
    """The last step, once every account is there."""
    users, made = want["users"], want["shares"]
    ids = {s["path"]: s["fileid"] for s in made if s["by"] == "Alice"}
    code, out = cli("shares", *FROM)
    same(code, 0, "shares")
    check("waiting" not in out, "nothing waits any more", out)
    same([lines(x) for x in Client(base, "Alice", users["Alice"]["app_passwords"][0]).recent_contacts()],
         [lines(x) for x in users["Alice"]["recent_contacts"]], "old shares are not contacts of today")
    check("looking but not downloading" in out, "the report says what is left out", out)
    same(sql(GRANTS).splitlines(), sorted([
        f"bob folder {ids['/Documents']} viewer by alice",
        f"bob folder {ids['/Empty folder']} editor by alice",
        f"bob folder {ids['/a']} viewer by alice",
        f"carol.smith folder {ids['/Empty folder']} viewer by bob",
        f"family folder {ids['/Photos']} editor by alice",
        "bob calendar work editor by alice",
        "family address_book contacts viewer by alice",
    ]), "who may do what")
    same(sql("SELECT g.name, g.description, string_agg(u.username, ',' ORDER BY u.username)"
             " FROM auth.subject_groups g JOIN auth.subject_group_members m ON m.group_id = g.id"
             " JOIN auth.users u ON u.id = m.member_user_id GROUP BY 1, 2 ORDER BY 1"),
         "Ausser-Haus|Außer Haus|carol.smith\nBuero-2.-OG|Büro 2. OG|alice,bob\nfamily||bob,carol.smith", "groups and their members")
    same(sql("SELECT n.note FROM inplace.nc_grant_notes n JOIN storage.role_grants g ON g.id = n.grant_id"),
         "The plan is in here", "the note on a share with a person")
    same(sql("SELECT t.name, string_agg(g.group_name, ',') FROM inplace.nc_systemtag_groups g"
             " JOIN inplace.nc_systemtags t ON t.id = g.tag_id GROUP BY 1"),
         "Wichtig 📌 (2)|Buero-2.-OG", "the group that may assign a restricted tag")
    same(sql("SELECT u.username, o.id, t.target FROM inplace.nc_share_targets t"
             " JOIN auth.users u ON u.id = t.recipient_id"
             " JOIN storage.nextcloud_object_ids o ON o.object_id = t.resource_id ORDER BY 1, 2").splitlines(),
         sorted([f"bob|{ids['/Documents']}|/Documents (2)", f"bob|{ids['/Photos']}|/Photos (2)",
          f"bob|{ids['/Empty folder']}|/Empty folder (2)", f"bob|{ids['/a']}|/a (2)", f"carol.smith|{ids['/Photos']}|",
          f"carol.smith|{ids['/Empty folder']}|/Empty folder (2)"], key=lambda x: (x.split("|")[0], int(x.split("|")[1]))),
         "where recipients had what was shared with them")

    fileid, due = want["shared_reminder"]
    bob = Client(base, "bob", users["bob"]["app_passwords"][0])
    same(bob.reminder(fileid), due, "bob's reminder on a folder of Alice's")
    same([p for p in bob.favorites() if p.startswith("Documents (")], want["shared_favorites"],
         "bob's favourites among Alice's files")
    film, lock = want["shared_lock"]
    same(Client(base, "Alice", users["Alice"]["app_passwords"][0]).lock_on(film), lock, "bob's lock on a file of Alice's")
    same(bob.collections("/remote.php/dav/calendars/bob", "calendar").get("work_shared_by_Alice"),
         want["shared_calendar"], "what bob set on Alice's calendar")
    # The running server remembers an account's groups for up to 30 s, and the
    # import is another process.
    def shared_albums():
        c = {u: Client(base, u, users[u]["app_passwords"][0]) for u in want["shared_albums"]}
        return {u: x.albums()["Family"] if u == "bob" else x.albums("sharedalbums") for u, x in c.items()}

    for _ in range(40):
        if shared_albums() == want["shared_albums"]:
            break
        time.sleep(1)
    same(shared_albums(), want["shared_albums"], "bob's album for Alice, a group and a link, with a photo of hers")
    link = next(i for kind, i in want["shared_albums"]["bob"]["people"] if kind == "3")
    s, page, _ = fetch(f"{base}/apps/photos/public/{link}")
    check(s == 200 and b"exif.jpg" in page, "the album's public link keeps its address", f"{s} {page[:300]!r}")

    print("  recipients reach what was shared with them, and nothing else")
    folder = {p: sql(f"SELECT object_id FROM storage.nextcloud_object_ids WHERE id = {i}")
              for p, i in ids.items()}
    for uid, path, status in (("bob", "/Documents", 200), ("bob", "/Photos", 200), ("bob", "/a", 200),
                              ("Carol.Smith", "/Photos", 200), ("Carol.Smith", "/Documents", 404)):
        _, body, _ = fetch(f"{base}/api/auth/login", "POST",
                           {"username": uid, "password": users[uid]["password"]})
        # A running server remembers who is in which group for 30 seconds.
        for _ in range(35):
            s, _, _ = fetch(f"{base}/api/folders/{folder[path]}/resources",
                            headers={"Authorization": f"Bearer {json.loads(body)['access_token']}"})
            if s == status:
                break
            time.sleep(1)
        same(s, status, f"{uid} opens Alice's {path}")

    print("  links keep their address, password, expiry date and limit")
    for s in (s for s in made if s["type"] == 3 and s["path"] != "/a"):
        api, opens = f"{base}/api/s/{s['token']}", 401 if s["password"] else 200
        same(fetch(api)[0], opens, f"link to {s['path']}")
        if s["password"]:
            same(fetch(f"{api}/verify", "POST", {"password": "Wrong-1!"})[0], 401, "wrong link password")
            same(fetch(f"{api}/verify", "POST", {"password": s["password"]})[0], 200, "link password")
        for old in (f"/index.php/s/{s['token']}", f"/s/{s['token']}/download"):
            same(fetch(base + old)[2], f"{base}/s/{s['token']}", f"{old} leads to the link's page")
    same(sql("SELECT item_name, max_downloads, download_count, m.label, m.note, to_char(r.expires_at"
             " AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS') FROM storage.shares s"
             " JOIN inplace.nc_share_meta m ON m.share_id = s.id"
             " JOIN storage.role_grants r ON r.subject_id = s.id"
             " WHERE s.id NOT IN (SELECT share_id FROM inplace.nc_federated_shares) ORDER BY 1"),
         "Music|||For the band||2099-12-31 23:59:59".replace("|||", "||0|")
         + "\narchive.zip||0|||\ndup||0|||\nletter.odt||0|||\nplan.md|3|1||Please read|", "links in detail")

    # A link that only takes uploads was left out until links could be that;
    # as a plain link it would show the folder. Sharing on got lost, too.
    # Clients and scripts name a share by it; Enoiko's own ids are not numbers.
    print("  links take uploads, and recipients share on, as before, under the same numbers")
    for s in (s for s in made if s["path"] != "/a" and s["by"] == "Alice"):
        _, body = Client(base, "Alice", users["Alice"]["app_passwords"][0]).request(
            "GET", f"/ocs/v2.php/apps/files_sharing/api/v1/shares?format=json&path={q(s['path'])}")
        got = [d["permissions"] for d in json.loads(body)["ocs"]["data"]
               if (d["share_type"], d.get("token")) == (s["type"], s["token"] if s["type"] else d.get("token"))]
        same(got, [s["permissions"]], f"what the share of {s['path']} allows")
        check(s["id"] in [d["id"] for d in json.loads(body)["ocs"]["data"]], f"the share of {s['path']} keeps its number",
              body.decode())
    drop = next(s["token"] for s in made if s["path"] == "/dup")
    dav = f"{base}/public.php/dav/files/{drop}"
    same(fetch(f"{dav}/one.bin")[0], 405, "a file drop shows nothing")
    same(sql(f"SELECT COUNT(*) FROM storage.role_grants WHERE resource_id = '{folder['/dup']}'"
             " AND subject_type::text = 'token'"), "0", "a file drop has no grant on the folder")
    same(fetch(f"{dav}/dropped.txt", "PUT", {"dropped": True})[0], 201, "a file drop takes uploads")
    alice = Client(base, "Alice", users["Alice"]["app_passwords"][0])
    check("dup/dropped.txt" in alice.tree(), "Alice has what was dropped", "")
    alice.delete_file("dup/dropped.txt")

    comments(base, want)

    print("  what is for looking only stays that, and links of calendars and invitations work")
    look, link = (next(s for s in made if s["path"] == "/a" and s["type"] == t) for t in (0, 3))
    same(fetch(f"{base}/api/s/{link['token']}")[0], 404, "a link for looking only is left out")
    bob = Client(base, "bob", users["bob"]["app_passwords"][0])
    _, body = bob.request("GET", "/ocs/v2.php/apps/files_sharing/api/v1/shares?format=json&shared_with_me=true")
    same([json.loads(d["attributes"]) for d in json.loads(body)["ocs"]["data"] if d["id"] == look["id"]],
         [[{"scope": "permissions", "key": "download", "value": False}]], "bob may look at /a, not download it")
    s, page, _ = fetch(f"{base}/remote.php/dav/public-calendars/{want['public_calendar']}?export")
    check(s == 200 and b"BEGIN:VTODO" in page, "the calendar's public link keeps its address", f"{s} {page[:300]!r}")
    party = "/remote.php/dav/calendars/Alice/personal/party.ics"
    for who, answer in (("guest", "accept"), ("other", "decline")):
        same(fetch(f"{base}/index.php/apps/dav/invitation/{answer}/{want['invitations'][who]}")[0], 200, f"{who}: {answer}")
    _, body = Client(base, "Alice", users["Alice"]["app_passwords"][0]).request("GET", party)
    lines_of = body.decode().replace("\r\n ", "").splitlines()
    same([re.search("PARTSTAT=([A-Z]+)", x)[1] for x in lines_of if x.startswith("ATTENDEE")],
         ["ACCEPTED", "DECLINED"], "guests answered by the links in their mails")

    s, body = Client(base, "Alice", users["Alice"]["app_passwords"][0]).request(
        "GET", "/ocs/v2.php/apps/files_sharing/api/v1/shares?format=json&path=/Documents/letter.odt")
    same([[d["share_with"], json.loads(d["attributes"])[0]["value"]] for d in json.loads(body)["ocs"]["data"]],
         [want["mailed"]], "a share by mail to two people")

    # As in Nextcloud: a client's share dialog uses its app password.
    alice = Client(base, "Alice", users["Alice"]["app_passwords"][0])
    api = "/ocs/v2.php/apps/files_sharing/api/v1/shares"
    s, body = alice.request("POST", f"{api}?format=json", body=b"path=/archive.zip&shareType=3",
                            headers={"Content-Type": "application/x-www-form-urlencoded"})
    same(s, 200, "an imported app password may share")
    if s == 200:
        made_now = json.loads(body)["ocs"]["data"]
        new = made_now["id"]
        same(made_now["expiration"], f"{date.today() + timedelta(20)} 23:59:59",
             "a new link ends when the administrator said")
        check(int(new) > 1_000_000, "new shares have numbers Nextcloud never gave", new)
        alice.request("DELETE", f"{api}/{new}", ok=(200,))

    # The group she is in has another name in Enoiko.
    s, _ = Client(base, "Carol.Smith", users["Carol.Smith"]["app_passwords"][0]).request(
        "POST", f"{api}?format=json", body=b"path=/empty.bin&shareType=3",
        headers={"Content-Type": "application/x-www-form-urlencoded"})
    same(s, 403, "who may not share still may not")

    print("  a second run changes nothing, also not what was changed in Enoiko")
    sql(f"DELETE FROM storage.role_grants WHERE resource_id = '{folder['/Documents']}'")
    before = sql(GRANTS)
    code, out = cli("shares", *FROM)
    same((code, sql(GRANTS)), (0, before), "second run")
    check("0 shares, 0 public links" in out, "second run imports nothing", out)


def federated(base: str, want: dict):
    """Shares with other servers go on, and neither those servers nor their
    accounts notice: tokens stay, and so does the number Nextcloud gave a
    share, by which the other server names it."""
    print("  shares with another server go on")
    other = Peer(want["federated"]["peer"])
    other.secrets |= {"remote0secret", "remote1secret"}
    api = "/ocs/v2.php/apps/files_sharing/api/v1"
    try:
        alice, gina = (Client(base, u, want["users"][u]["app_passwords"][0]) for u in ("Alice", "gina"))

        def sent(by=alice, path="/Documents/plan.md", reshares="false") -> dict:
            _, body = by.request("GET", f"{api}/shares?format=json&reshares={reshares}&path={q(path)}")
            return {s["share_with"]: s for s in json.loads(body)["ocs"]["data"] if s["share_type"] == 6}
        shares = sent()
        same({w: (s["id"], s["token"], s["permissions"]) for w, s in shares.items()},
             {s["with"]: (s["id"], s["token"], 19) for s in want["federated"]["sent"]}, "shares with another server")
        carla, dora = want["federated"]["sent"]
        same(fetch(f"{base}/public.php/webdav/", "PROPFIND", headers={
            "Depth": "0", "Authorization": "Basic " + base64.b64encode(f"{carla['token']}:".encode()).decode()})[0],
            207, "the other server reaches what was shared with it")
        same(other.tell(base, "SHARE_DECLINED", dora["id"], "wrong"), 400, "a wrong secret takes nothing back")
        same(other.tell(base, "SHARE_DECLINED", dora["id"], dora["token"]), 201, "the other server gives a share back")
        same(list(sent()), [carla["with"]], "which is gone here, too")

        # Three servers: Carla passed Alice's file on, gina what came from there.
        erik, fritz, henry, ida = (want["federated"]["passed_on"][w] for w in ("erik", "fritz", "henry", "ida"))
        passed = sent(reshares="true")
        same({w: (s["id"], s["token"]) for w, s in passed.items()},
             {s["with"]: (s["id"], s["token"]) for s in (carla, erik, fritz)},
             "what an account elsewhere passed on is Alice's to see")
        same(other.tell(base, "RESHARE_UNDO", erik["id"], erik["token"]), 201, "they take it back")
        alice.request("DELETE", f"{api}/shares/{passed[fritz['with']]['id']}", ok=(200,))
        same(other.tell(base, "REQUEST_RESHARE", carla["id"], carla["token"], senderId="88",
                        shareWith=f"greta@{other.url}"), 201, "an imported share can be passed on")
        same(set(sent(reshares="true")), {carla["with"], f"greta@{other.url}"}, "what is passed on after that")
        alice.request("DELETE", f"{api}/shares/{shares[carla['with']]['id']}", ok=(200,))

        tree = gina.tree()
        check("From afar/hello.txt" in tree, "a share from another server is where it was", str(sorted(tree)))
        same([p for p, v in tree.items() if v["favorite"] == "1"], ["From afar/hello.txt"], "a favourite in it")
        _, body = gina.request("GET", f"{gina.files}/From%20afar/hello.txt")
        same(body, FILE, "a file on another server")
        mine = sent(gina, "/From afar")
        same({w: (s["id"], s["token"]) for w, s in mine.items()},
             {s["with"]: (s["id"], s["token"]) for s in (henry, ida)},
             "what gina passed on")
        gina.request("DELETE", f"{api}/shares/{mine[ida['with']]['id']}", ok=(200,))
        same(other.tell(base, "RESHARE_UNDO", henry["id"], henry["token"]), 201, "the owner's server takes it back")
        same(sent(gina, "/From afar"), {}, "which is gone here, too")
        gina.request("POST", f"{api}/shares?format=json", ok=(200,), body=urllib.parse.urlencode(
            {"path": "/From afar", "shareType": 6, "shareWith": f"karl@{other.url}"}).encode(),
            headers={"Content-Type": "application/x-www-form-urlencoded"})
        _, body = gina.request("GET", f"{api}/remote_shares/pending?format=json")
        waiting = json.loads(body)["ocs"]["data"]
        same([(w["name"], w["remote_id"], w["owner"]) for w in waiting], [("/Later", "41", "Carla Remote")],
             "a share nobody accepted yet")
        _, body = gina.request("GET", "/ocs/v2.php/apps/notifications/api/v2/notifications?format=json")
        same([n["object_id"] for n in json.loads(body)["ocs"]["data"] if n["object_type"] == "remote_share"],
             [w["id"] for w in waiting], "it can still be accepted from the notification")
        gina.request("DELETE", f"{api}/remote_shares/pending/{waiting[0]['id']}", ok=(200,))
        same(other.tell(base, "SHARE_UNSHARED", "40", "remote0secret"), 201, "the other server takes its share back")
        check("From afar" not in gina.tree(), "which is gone here, too", "")
        same([(t["notificationType"], t["providerId"], t["notification"]["sharedSecret"]) for t in other.told],
             [("SHARE_UNSHARED", fritz["id"], fritz["token"]), ("RESHARE_UNDO", fritz["there"], fritz["token"]),
              ("SHARE_UNSHARED", carla["id"], carla["token"]),
              ("SHARE_UNSHARED", ida["there"], ida["token"]), ("RESHARE_UNDO", ida["there"], ida["token"]),
              ("REQUEST_RESHARE", "40", "remote0secret"), ("SHARE_DECLINED", "41", "remote1secret")],
             "what the other server is told, by the names it knows")
    finally:
        other.stop()


def tag_rules(base: str, want: dict):
    print("  rules tag new files as they did in Nextcloud")
    rules = "SELECT COUNT(*) FROM inplace.nc_flow_rules"
    same(sql(rules), "18", "every rule came over once")
    for uid, w in want["tag_rules"].items():
        same(Client(base, uid, want["users"][uid]["app_passwords"][0]).tagged_by_rule(w), w,
             f"{uid}: tags given by rules")
    written = Path("/tmp/nc-import-script.txt")
    written.unlink(missing_ok=True)
    alice = Client(base, "Alice", want["users"]["Alice"]["app_passwords"][0])
    alice.put_file("r-script.txt", b"scanned ", 1_700_000_000)
    for _ in range(40):
        if written.exists() and b":" in written.read_bytes():
            break
        time.sleep(0.5)
    same(written.exists() and written.read_text(), "scanned Alice:Alice/files/r-script.txt\n", "a rule runs its command")
    alice.delete_file("r-script.txt")
    alice.purge("r-script.txt")
    sql("DELETE FROM inplace.nc_flow_rules WHERE name = 'about r-mime'")
    cli("shares", *FROM)
    same(sql(rules), "17", "a rule deleted in Enoiko does not come back")


def activities(base: str, uid: str, want: dict):
    """The stream, up to what happened in Enoiko since."""
    got = {e["activity_id"]: e for e in Client(base, uid, want["app_passwords"][0]).activities()}
    stream = {e["activity_id"]: e for e in want["activities"]}
    same([i for i in got if i <= max(stream, default=0)], list(stream), f"{uid}: activities")
    for i, e in stream.items():
        if i in got:
            same(got[i], e, f"{uid}: activity {i}, {e['subject']}")


def sso(base: str, idp: Idp, sub: str, name: str, email: str | None = None) -> str:
    """Sign in like a browser; the account's name, or why there was none."""
    idp.login(sub, name, email)
    url, _ = browse(f"{base}/apps/user_oidc/login/1")
    query = urllib.parse.parse_qs(urllib.parse.urlsplit(url).query)
    if "oidc_code" not in query:
        return query.get("login_error", [url])[0]
    req = urllib.request.Request(f"{base}/api/auth/oidc/exchange", method="POST",
                                 data=json.dumps({"code": query["oidc_code"][0]}).encode(),
                                 headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=60) as r:
        return json.load(r)["user"]["full"]["user"]["username"]


def sign_ins(base: str, idp: Idp):
    """Everybody lands in the account they had, and nobody in another's."""
    count = "SELECT COUNT(*) FROM auth.users"
    before = sql(count)
    # No provider here says anything about `email_verified`, and gina's
    # address has changed: neither matters to Nextcloud.
    for sub, name, email in (("sub-frank", "Frank", "frank@example.com"),
                             ("sub-gina", "gina", "new@example.com"),
                             ("sub-carol", "Carol.Smith", None), ("sub-alice", "alice", None)):
        same(sso(base, idp, sub, name, email), name.lower(), f"{name} signs in with SSO")
        same(sso(base, idp, sub, f"{name}-renamed", email), name.lower(), f"{name} again, renamed")
    same(urllib.parse.urlsplit(idp.redirect_uris[-1]).path, "/apps/user_oidc/code",
         "the provider sees Nextcloud's callback")
    same(sso(base, idp, "sub-other", "gina"), "already_linked_elsewhere",
         "who is given gina's name does not get her account")
    same(sso(base, idp, "sub-eve", "eve space"), "nextcloud_account_not_moved",
         "an account that stayed in Nextcloud")
    same(sql(count), before, "no sign-in made a second account")
    same(sso(base, idp, "sub-zoe", "zoe", "zoe@example.com"), "zoe", "somebody new gets an account")


def scenario(server: Server, want: dict):
    base, users = server.base, want["users"]
    idp = Idp(want["idp"]["host"], want["idp"]["port"])

    print("check: lists every account, names the one that cannot come over")
    code, out = cli("check", *FROM)
    same(code, 1, "check exits 1 when an account cannot be imported")
    check("eve space" in out and "CANNOT" in out, "check names the refused account", out)
    code, _ = cli("import", *FROM, "--user", "Alice", "--dry-run")
    same((code, sql("SELECT COUNT(*) FROM auth.users WHERE username = 'alice'")), (0, "0"),
         "a dry run writes nothing")

    print("a wrong instance id is refused before anything is written")
    code, out = cli("import", *FROM, "--user", "Alice", env={"OXICLOUD_NEXTCLOUD_INSTANCE_ID": "other"})
    same((code, sql("SELECT COUNT(*) FROM auth.users WHERE username = 'alice'")), (2, "0"),
         "instance id mismatch")

    print("Alice alone, everyone else stays on Nextcloud")
    # The activity stream would call every imported file one Alice created.
    sql("CREATE SCHEMA probe; CREATE TABLE probe.seen (quiet text);"
        " CREATE FUNCTION probe.note() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN"
        " INSERT INTO probe.seen VALUES (current_setting('inplace.no_activity', true)); RETURN NULL; END $$;"
        " CREATE TRIGGER probe AFTER INSERT OR UPDATE ON storage.files FOR EACH ROW EXECUTE FUNCTION probe.note()")
    code, out = imports("--user", "Alice")
    same(code, 0, "import of Alice")
    check("`privacyUrl` of the theming" in out, "what Enoiko refuses of the theming is named", out)
    for _ in range(20):  # a running server looks every few seconds
        if theming(base) == want["theming"]:
            break
        time.sleep(0.5)
    same(theming(base), want["theming"], "name, colours, logo and background")
    # Nextcloud keeps some switches as 1, which is not how the others say "on".
    settings = "SELECT configkey || '=' || configvalue FROM inplace.nc_appconfig ORDER BY 1"
    check("6 settings of the administrator" in out, "the report counts the settings for sharing", out)
    same(sql(settings).splitlines(), sorted([
        "link_defaultExpDays=20", "shareapi_default_expire_date=yes", "shareapi_default_internal_expire_date=no",
        "shareapi_exclude_groups=yes", r'shareapi_exclude_groups_list=["Au\u00dfer Haus"]',
        "shareapi_expire_after_n_days=20"]), "the administrator's settings for sharing")
    # An administrator's change, here back to the default, outlives later runs.
    sql("DELETE FROM inplace.nc_appconfig WHERE configkey = 'shareapi_default_internal_expire_date'")
    sql("DELETE FROM inplace.nc_theming; DELETE FROM inplace.nc_theming_images")
    same(sql("SELECT DISTINCT quiet FROM probe.seen"), "on", "the import leaves no activities")
    sql("DROP SCHEMA probe CASCADE")
    compare(base, "Alice", users["Alice"])
    same(sql("SELECT COUNT(*) FROM auth.users WHERE username IN ('bob','carol.smith','dave','frank')"),
         "0", "nobody else was imported")
    c0 = Client(base, "Alice", users["Alice"]["app_passwords"][0])
    s, _ = Client(base, "bob", users["bob"]["app_passwords"][0]).request("GET", "/ocs/v2.php/cloud/user")
    same(s, 401, "bob cannot sign in yet")

    # Entries on files of bob's wait for him; who he is, too.
    got, stream = ([e["activity_id"] for e in s] for s in (c0.activities(), users["Alice"]["activities"]))
    late = [i for i in stream if i not in got]
    same(got, [i for i in stream if i in got], "Alice's activities, in Nextcloud's order")
    check(len(late) >= 2, "activities on bob's files wait for bob", repr(late))

    print("shares wait for the accounts they are for")
    same(sql("SELECT name FROM inplace.nc_flow_rules WHERE name IN ('about r-office', 'about r-not-family')"),
         "", "rules about groups wait for the groups")
    code, out = cli("shares", *FROM)
    same(code, 0, "shares with only Alice")
    check("5 public links" in out and "waiting" in out and "bob" in out, "links come, bob's shares wait", out)

    print("a second import is refused; --replace starts over from stored content")
    c = Client(base, "Alice", users["Alice"]["app_passwords"][0])
    c.put_file("only in Enoiko.txt", b"new\n", 1_700_000_000)
    new_id = c.tree()["only in Enoiko.txt"]["fileid"]
    # Changed under the old ETag, as a client's upload does; then it has a new one.
    old = users["Alice"]["tree"][".hidden"]["etag"]
    for body, status in ((b"changed\n", 204), (b"again\n", 412)):
        s, _ = c.request("PUT", f"{c.files}/.hidden", body=body, headers={"If-Match": old})
        same(s, status, "an upload over the old ETag")
    check(c.tree()[".hidden"]["etag"] != old, "a changed file has another ETag")
    for _ in range(40):  # the worker that fills the stream runs every few seconds
        new = [e["activity_id"] for e in c.activities() if e["object_name"] == "/only in Enoiko.txt"]
        if new:
            break
        time.sleep(0.5)
    check(bool(new) and min(new) > stream[0] + 1000, "new activities come after Nextcloud's", repr(new))
    highest = max(int(v["fileid"]) for u in users.values() for v in u["tree"].values())
    check(int(new_id) > highest + 1000, "ids of new files stay clear of Nextcloud's", new_id)
    code, out = imports("--user", "Alice")
    same(code, 1, "second import without --replace")
    check("only in Enoiko.txt" in c.tree(), "a refused import changes nothing")
    code, out = imports("--user", "Alice", "--replace")
    same(code, 0, "import --replace")
    check("1 OAuth2 clients, two-factor sign-in (TOTP)" in out, "the report names both", out)
    same(sql("SELECT COUNT(*) FROM inplace.nc_theming"), "0", "the theming is taken over once")
    check("shareapi_default_internal_expire_date" not in sql(settings), "so are the settings for sharing", "")
    m = re.search(r"(\d+) files in .*?(\d+) already stored\), (\d+) old versions", out)
    check(bool(m) and int(m[1]) + int(m[3]) == int(m[2]), "no content is read twice", out)
    server.stop()  # it still knows the deleted account (playbook)
    server.start()

    second_factor(base, "Alice", users["Alice"])
    oauth(base, "Alice", users["Alice"], want["oauth_client"], live=False)

    print("single sign-on works like in Nextcloud, for who is here")
    same(sql("SELECT value FROM auth.admin_settings WHERE key = 'oidc.client_secret'"), "not-a-secret",
         "the provider's settings came along")
    same(sso(base, idp, "sub-bob", "bob", "bob@example.com"), "nextcloud_account_not_moved",
         "bob is told to wait")
    same(sql("SELECT COUNT(*) FROM auth.users WHERE username LIKE 'bob%'"), "0",
         "and gets no empty account that his own would run into")

    print("an account with missing content stays switched off until it is complete")
    bring_back = take_away("bob", users["bob"]["tree"]["archive.zip"]["fileid"])
    try:
        code, out = imports("--user", "bob")
        same(code, 1, "import with a missing file fails")
        check("files/archive.zip: cannot read its content" in out, "the missing file is named", out)
        same(sql("SELECT active FROM auth.users WHERE username = 'bob'"), "f", "bob is switched off")
    finally:
        bring_back()

    print("the rest")
    code, out = imports("--all")
    check("3 people, groups and links" in out, "the report counts album shares", out)
    same(code, 1, "--all reports the account that cannot come over")
    check("ALLOW_LOCAL_REMOTE_SERVERS" in out, "the report says what Paperless at home needs", out)
    for uid, w in users.items():
        if not w.get("disabled"):
            compare(base, uid, w)
    oauth(base, "Carol.Smith", users["Carol.Smith"], want["oauth_client"], live=True)
    same(sql("SELECT COUNT(*) FROM inplace.nc_oauth_grants g JOIN auth.users u ON u.id = g.user_id"
             " WHERE u.username = 'bob'"), "0", "a code nobody redeemed does not come over")
    same(sql("SELECT COUNT(*) FROM inplace.nc_totp"), "1", "a TOTP secret never confirmed does not come over")
    same(sql("SELECT active FROM auth.users WHERE username = 'dave'"), "f", "dave stays disabled")
    s, _ = Client(base, "dave", users["dave"]["app_passwords"][0]).request("GET", "/ocs/v2.php/cloud/user")
    same(s, 401, "dave cannot sign in")
    same(sql("SELECT federation_issuer || '|' || federation_subject || '|' || sso_pending"
             " FROM auth.users WHERE username = 'frank'"),
         f"{want['idp']['issuer']}|{users['Frank']['sub']}|false", "Frank's SSO identity is linked")
    same(sql("SELECT federation_subject IS NULL, sso_pending FROM auth.users WHERE username = 'gina'"),
         "t|t", "Gina is matched at her first SSO sign-in")
    same(sql("SELECT storage_quota_bytes FROM auth.users WHERE username = 'alice'"), str(5 << 30),
         "Alice's quota")
    # One reference too few and garbage collection deletes a live file's
    # content; one too many and it is never freed.
    same(sql("SELECT COUNT(*) FROM storage.chunk_manifests m WHERE ref_count <>"
             " (SELECT COUNT(*) FROM storage.files f WHERE f.blob_hash = m.file_hash)"
             " + (SELECT COUNT(*) FROM inplace.nc_file_versions v WHERE v.blob_hash = m.file_hash)"),
         "0", "every stored content is referenced once per file and version")
    same(sql("SELECT COUNT(*) FROM inplace.nc_file_versions v JOIN storage.files f ON f.id = v.file_id"
             " JOIN storage.drives d ON d.id = f.drive_id JOIN auth.users u ON u.id = d.default_for_user"
             " WHERE f.is_trashed AND u.username = 'alice'"), "1", "a deleted file keeps its versions")
    sign_ins(base, idp)
    print("shares, the last step")
    shares(base, want)
    federated(base, want)
    tag_rules(base, want)
    for uid, w in users.items():
        if "activities" in w:
            activities(base, uid, w)
    code, out = cli("status")
    check(all(f"{u}: imported" in out for u in users), "status lists every account", out)


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--base-url", required=True)
    ap.add_argument("--server-config", required=True)
    ap.add_argument("--expected", required=True)
    a = ap.parse_args()
    server = Server(a.base_url, a.server_config)
    server.start()
    try:
        scenario(server, json.loads(Path(a.expected).read_text()))
    finally:
        if os.environ["NC_IMPORT_KEEP"] != "1":
            server.stop()
    print(f"{len(FAILED)} checks failed" if FAILED else "all checks passed")
    return 1 if FAILED else 0


if __name__ == "__main__":
    sys.exit(main())
