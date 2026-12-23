#!/usr/bin/env python3
"""The whole move, in the order of the playbook, with a Nextcloud that stays
in use until the switch and a desktop client that notices nothing.

`verify.py` asks whether one import is right. This asks whether the steps
fit together: import early while people go on working, bring over what they
changed, switch the address, last the shares.

Run by `run.sh rehearsal`. Standard library only, and `nextcloudcmd`.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import verify  # noqa: E402
from client import Client, q  # noqa: E402
from seed import T0, Seeder, cal, calendar_objects, cards  # noqa: E402
from verify import FROM, Server, check, cli, compare, imports, same  # noqa: E402

CONTAINER = os.environ["NC_REF_CONTAINER"]
WORK = Path(os.environ["NC_IMPORT_WORK"])


class Desktop:
    """The desktop client's sync engine with its folder and journal."""

    def __init__(self, base: str, uid: str, password: str):
        self.base, self.uid, self.password = base, uid, password
        self.dir = WORK / "desktop" / uid
        self.dir.mkdir(parents=True)

    def sync(self, what: str):
        r = subprocess.run(["nextcloudcmd", "--non-interactive", "-h", "-u", self.uid, "-p", self.password,
                            str(self.dir), self.base], capture_output=True, text=True, errors="replace")
        (WORK / f"desktop-{self.uid}.log").write_text(r.stdout + r.stderr)
        same(r.returncode, 0, f"{self.uid}: desktop client: {what}")

    def files(self) -> dict[str, tuple[int, str]]:
        """path → inode and content. A file fetched again is a new inode."""
        return {str(p.relative_to(self.dir)): (p.stat().st_ino, hashlib.sha256(p.read_bytes()).hexdigest())
                for p in self.dir.rglob("*") if p.is_file() and ".sync_" not in p.name and p.name != ".nextcloudsync.log"}


def go_on_working(nc: Seeder, want: dict):
    """A day on Nextcloud after the early import: something of every kind."""
    users = want["users"]
    alice, bob = (Client(nc.base, u, users[u]["app_passwords"][0]) for u in ("Alice", "bob"))
    for c in (alice, bob):
        c.put_file("Documents/new.txt", b"written after the import\n", T0 + 500)
        c.put_file("Documents/notes.txt", f"{c.uid}: edited after the import\n".encode(), T0 + 50_000)
        for old, new in (("dup/one.bin", "dup/renamed.bin"), ("a/b", "moved b")):
            c.request("MOVE", f"{c.files}/{q(old)}", ok=(201,),
                      headers={"Destination": f"{nc.base}{c.files}/{q(new)}"})
        c.delete_file("old.txt")
        gone = next(t for t in c.trash() if t["name"] == "draft.txt")
        c.request("MOVE", f"/remote.php/dav/trashbin/{c.uid}/trash/{q(gone['segment'])}", ok=(201,),
                  headers={"Destination": f"{nc.base}/remote.php/dav/trashbin/{c.uid}/restore/draft.txt"})
        c.favorite("Documents/new.txt")
        home = f"/remote.php/dav/calendars/{c.uid}/personal"
        simple, allday, *_ = calendar_objects(c.uid)
        c.request("PUT", f"{home}/{simple}", ok=(204,), headers={"Content-Type": "text/calendar"}, body=cal(
            "BEGIN:VEVENT", f"UID:{simple[:-4]}", "DTSTAMP:20260102T000000Z",
            "DTSTART:20260311T090000Z", "DTEND:20260311T100000Z", "SUMMARY:Dentist, a day later", "END:VEVENT"))
        c.request("DELETE", f"{home}/{q(allday)}", ok=(204,))
        c.request("DELETE", f"/remote.php/dav/addressbooks/users/{c.uid}/contacts/{next(iter(cards(c.uid)))}",
                  ok=(204,))
        sums = users[c.uid]["sha256"]
        for path in [p for p in sums if p in ("dup/one.bin", "old.txt") or p.startswith("a/b/")]:
            del sums[path]
        sums["Documents/notes.txt"] = hashlib.sha256(f"{c.uid}: edited after the import\n".encode()).hexdigest()
        sums["Documents/new.txt"] = hashlib.sha256(b"written after the import\n").hexdigest()
    # Shared calendars: bob names one for himself, Carol does not want the
    # one her group got.
    alice.request("POST", "/remote.php/dav/calendars/Alice/personal/", ok=(200,), body=(
        '<?xml version="1.0"?><o:share xmlns:d="DAV:" xmlns:o="http://owncloud.org/ns">'
        "<o:set><d:href>principal:principals/groups/family</d:href></o:set></o:share>").encode(),
        headers={"Content-Type": "application/xml"})
    bob.customise("work_shared_by_Alice", "Alice at work", "#112233")
    carol = Client(nc.base, "Carol.Smith", users["Carol.Smith"]["app_passwords"][0])
    carol.request("DELETE", "/remote.php/dav/calendars/Carol.Smith/personal_shared_by_Alice/", ok=(204,))
    # A new phone, and one that was lost: its password must not come back.
    account = {"uid": "bob", "password": users["bob"]["password"]}
    users["bob"]["app_passwords"].append(nc.token(account, "New phone"))
    want["lost"] = users["bob"]["app_passwords"].pop(1)
    lost = next(t["id"] for t in json.loads(nc.occ("user:auth-tokens:list", "--output=json", "bob"))
                if t["name"] == "Desktop")
    nc.occ("user:auth-tokens:delete", "bob", str(lost))


def remember(nc: Seeder, want: dict):
    """What clients see on Nextcloud in its last minute."""
    users = want["users"]
    for uid, u in users.items():
        if u.get("disabled"):
            continue
        c = Client(nc.base, uid, u["app_passwords"][0])
        u |= c.account()
        u["activities"] = c.activities()
        u["recent_contacts"] = c.recent_contacts()
    # Looking without downloading is not to be had in Enoiko (see the report).
    bob = users["bob"]
    for path in [p for p in bob["tree"] if p.startswith("a (2)")]:
        del bob["tree"][path]


def recipients_own(base: str, users: dict):
    """What bob does to calendars shared with him is his alone."""
    alice, bob = (Client(base, u, users[u]["app_passwords"][0]) for u in ("Alice", "bob"))
    calendars = lambda c: c.collections(f"/remote.php/dav/calendars/{c.uid}", "calendar")  # noqa: E731
    hers, his = calendars(alice), calendars(bob)
    bob.customise("personal_shared_by_Alice", "Hers", "#445566")
    bob.request("DELETE", "/remote.php/dav/calendars/bob/work_shared_by_Alice/", ok=(204,))
    del his["work_shared_by_Alice"]
    his["personal_shared_by_Alice"] |= {"name": "Hers", "color": "#445566"}
    same(calendars(bob), his, "bob renames one shared calendar and removes the other")
    same(calendars(alice), hers, "Alice's calendars stay as they are")
    s, _ = bob.request("PROPFIND", "/remote.php/dav/calendars/bob/work_shared_by_Alice/")
    same(s, 404, "a calendar bob removed")


def scenario(early: Server, base: str, want: dict):
    users = want["users"]
    nc = Seeder(base, CONTAINER)
    desktops = {u: Desktop(base, u, users[u]["app_passwords"][0]) for u in ("Alice", "bob")}
    for d in desktops.values():
        d.sync("first sync with Nextcloud")

    print("early, Nextcloud in use: one account, then the rest")
    same(imports("--user", "Alice")[0], 0, "import of Alice")
    compare(early.base, "Alice", users["Alice"])
    imports("--all")
    compare(early.base, "bob", users["bob"])

    go_on_working(nc, want)
    for d in desktops.values():
        d.sync("last sync with Nextcloud")
    remember(nc, want)

    print("the switch: Nextcloud stops, a short run brings what changed")
    subprocess.run(["docker", "stop", CONTAINER], check=True, capture_output=True)
    early.stop()
    code, out = imports("--all", "--replace")
    same(code, 1, "--all --replace names what it leaves out")
    for uid in ("Alice", "bob"):  # tried out above
        check(f"{uid}: LEFT OUT" in out, f"--all does not delete {uid}'s account, which was used", out)
    check("gina: LEFT OUT" not in out and "gina: done" in out, "an unused account is imported again", out)
    code, out = imports("--user", "Alice", "--user", "bob", "--replace")
    same(code, 0, "the tried out accounts again, by name")
    code, out = cli("shares", *FROM)
    print(out)
    same(code, 0, "shares")

    print("one account once more: what the others have of it comes back")
    same(imports("--user", "Alice", "--replace")[0], 0, "Alice again")
    same(cli("shares", *FROM)[0], 0, "shares again")

    before = {}
    for uid, d in desktops.items():
        (d.dir / "Documents/plan.md").write_text("written during the switch\n")
        (d.dir / "offline.txt").write_text("new during the switch\n")
        before[uid] = d.files()
    os.environ["OXICLOUD_SERVER_PORT"] = base.rsplit(":", 1)[1]
    server = Server(base, early.config)
    server.start()
    try:
        for uid, u in users.items():
            if not u.get("disabled"):
                compare(base, uid, u)
                verify.activities(base, uid, u)
        verify.comments(base, want)
        fileid, due = want["shared_reminder"]
        same(Client(base, "bob", users["bob"]["app_passwords"][0]).reminder(fileid), due,
             "bob's reminder on a folder of Alice's")
        same(Client(base, "bob", want["lost"]).request("GET", "/ocs/v2.php/cloud/user")[0], 401,
             "an app password revoked after the early import is refused")
        # bob before Alice: what she wrote is in a folder she shares with him.
        for uid, d in reversed(desktops.items()):
            d.sync("first sync with Enoiko")
            after = d.files()
            same(sorted(after), sorted(before[uid]), f"{uid}: desktop: the same files")
            same([p for p in after if p in before[uid] and after[p] != before[uid][p]], [],
                 f"{uid}: desktop: no file fetched again")
            c = Client(base, uid, users[uid]["app_passwords"][0])
            for p in ("Documents/plan.md", "offline.txt"):
                same(c.request("GET", f"{c.files}/{q(p)}")[1], (d.dir / p).read_bytes(), f"{uid}: desktop: {p} arrived")
        recipients_own(base, users)
    finally:
        if os.environ["NC_IMPORT_KEEP"] != "1":
            server.stop()


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--base-url", required=True)
    ap.add_argument("--nextcloud-url", required=True)
    ap.add_argument("--server-config", required=True)
    ap.add_argument("--expected", required=True)
    a = ap.parse_args()
    shutil.rmtree(WORK / "desktop", ignore_errors=True)
    early = Server(a.base_url, a.server_config)
    early.start()
    try:
        scenario(early, a.nextcloud_url, json.loads(Path(a.expected).read_text()))
    finally:
        if early.process.poll() is None:
            early.stop()
    print(f"{len(verify.FAILED)} checks failed" if verify.FAILED else "all checks passed")
    return 1 if verify.FAILED else 0


if __name__ == "__main__":
    sys.exit(main())
