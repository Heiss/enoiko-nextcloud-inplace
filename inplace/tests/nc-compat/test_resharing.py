"""Recipients pass shared items on, as in Nextcloud, and never with more than
they have. Measured on the 35.0.4 reference and passing against both sides.

Alice owns, Bob gets a share and passes it on to the admin account.
Regressions it would catch: a recipient handing out write access they do not
have, taking over a share of the owner's, or leaving a link behind that
outlives their own access.
"""

from __future__ import annotations

import re
import time
import urllib.parse
import uuid

import pytest
import requests

API = "/ocs/v2.php/apps/files_sharing/api/v1/shares"
OWNER, BOB, THIRD = "Alice", "bob", "admin"


class Person:
    def __init__(self, target, uid):
        cred = target["users"][uid]
        self.base, self.login = target["base_url"], cred["login"]
        self.s = requests.Session()
        self.s.auth = (cred["login"], cred["app_password"])
        self.s.headers["OCS-APIRequest"] = "true"

    def ocs(self, method, path="", **kw):
        for _ in range(24):
            r = self.s.request(method, f"{self.base}{API}{path}",
                               params={"format": "json", **kw.pop("params", {})}, **kw)
            if r.status_code != 429:
                break
            time.sleep(5)  # Nextcloud limits how fast shares are made.
        return r.status_code, r.json()["ocs"]["data"]

    def share(self, path, to=None, kind=0, **kw):
        data = {"path": path, "shareType": kind, **kw}
        if to:
            data["shareWith"] = to.login
        return self.ocs("POST", data=data)

    def change(self, share, **kw):
        return self.ocs("PUT", f"/{share}", data=kw)

    def withdraw(self, share):
        return self.ocs("DELETE", f"/{share}")[0]

    def list(self, **params):
        status, data = self.ocs("GET", params=params)
        assert status == 200, data
        return {str(s["id"]): s for s in data}

    def dav(self, method, path, **kw):
        return self.s.request(
            method, f"{self.base}/remote.php/dav/files/{self.login}{urllib.parse.quote(path)}", **kw)

    def letters(self, path):
        r = self.dav("PROPFIND", path, headers={"Depth": "0"}, data=(
            '<d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">'
            "<d:prop><oc:permissions/></d:prop></d:propfind>"))
        return re.findall("<oc:permissions>([^<]*)", r.text)[0] if r.status_code == 207 else None


@pytest.fixture()
def people(target):
    return [Person(target, uid) for uid in (OWNER, BOB, THIRD)]


@pytest.fixture()
def folder(people):
    """A folder of Alice's with a folder and a file in it."""
    alice = people[0]
    path = f"/reshare-{uuid.uuid4().hex[:8]}"
    assert alice.dav("MKCOL", path).status_code == 201
    assert alice.dav("MKCOL", f"{path}/sub").status_code == 201
    assert alice.dav("PUT", f"{path}/f.txt", data=b"x").status_code == 201
    yield path
    alice.dav("DELETE", path)


def _ok(answer):
    status, data = answer
    assert status == 200, data
    return data


def _here(shares, path):
    return {k: s for k, s in shares.items() if path.strip("/") in s["path"]}


@pytest.mark.parametrize("held, given, refused", [
    # Without the share bit nothing is passed on, not even reading.
    (1, [], [1, 17, 31, None]),
    (15, [], [1, 17, 31, None]),
    (17, [1, 17], [3, 5, 31, None]),
    (21, [1, 17, 5], [3, 31, None]),
    (31, [1, 17, 31, None], []),
])
def test_nobody_gives_more_than_they_have(people, folder, held, given, refused):
    alice, bob, third = people
    _ok(alice.share(folder, bob, permissions=held))
    for bits in refused:
        extra = {} if bits is None else {"permissions": bits}
        for path in (folder, f"{folder}/sub"):
            status, data = bob.share(path, third, **extra)
            assert status == 403, (held, bits, data)
    assert not _here(third.list(shared_with_me="true"), folder)
    for bits in given:
        extra = {} if bits is None else {"permissions": bits}
        s = _ok(bob.share(folder, third, **extra))
        assert (s["uid_owner"], s["uid_file_owner"]) == (bob.login, alice.login)
        assert s["path"] == folder
        assert bool(s["permissions"] & 16) == (bits is None or bits & 16 != 0)
        assert bob.withdraw(s["id"]) == 200
    status, link = bob.share(folder, kind=3)
    assert status == (200 if held & 16 else 403), link


def test_a_reshare_is_not_raised_later(people, folder):
    """Changing a share is the other way to give more."""
    alice, bob, third = people
    mine = _ok(alice.share(folder, bob, permissions=17))["id"]
    s = _ok(bob.share(folder, third, permissions=1))["id"]
    assert bob.change(s, permissions=31)[0] == 403
    # Neither may a recipient change the share they got.
    assert bob.change(mine, permissions=31)[0] in (403, 404)
    assert third.change(s, permissions=17)[0] in (403, 404)
    assert third.share(folder, bob)[0] in (403, 404)
    # And writing is still refused where it counts.
    third_path = next(iter(_here(third.list(shared_with_me="true"), folder).values()))["path"]
    assert third.dav("PUT", f"{third_path}/new.txt", data=b"x").status_code == 403


def test_the_owner_stays_in_charge(people, folder):
    alice, bob, third = people
    mine = _ok(alice.share(folder, bob, permissions=31))["id"]
    assert bob.letters(folder).startswith("SRG")
    s = _ok(bob.share(folder, third, permissions=31))["id"]
    link = _ok(bob.share(f"{folder}/sub", kind=3))
    # Bob sees what he made, Alice sees it when she asks for reshares.
    assert set(bob.list(path=folder)) == {str(s)}
    assert set(alice.list(path=folder)) == {str(mine)}
    everything = alice.list(path=folder, reshares="true")
    assert set(everything) == {str(mine), str(s)}
    assert everything[str(s)]["uid_owner"] == bob.login and everything[str(s)]["can_edit"]
    assert set(alice.list(path=folder, reshares="true", subfiles="true")) == {str(link["id"])}
    # What Bob made is not Alice's to make again, nor Bob's to give her.
    again = _ok(alice.share(folder, third, permissions=1))
    assert (str(again["id"]), again["uid_owner"]) == (str(s), bob.login)
    assert bob.share(folder, alice)[0] == 403
    # She changes and removes it.
    changed = _ok(alice.change(s, permissions=1))
    assert (changed["permissions"], changed["uid_owner"]) == (1, bob.login)
    assert alice.withdraw(link["id"]) == 200
    assert not bob.list(path=f"{folder}/sub")


def test_what_someone_passed_on_ends_with_their_share(people, folder):
    """People keep the item and it is the owner's share now; links end."""
    alice, bob, third = people
    mine = _ok(alice.share(folder, bob, permissions=31))["id"]
    s = _ok(bob.share(folder, third, permissions=31))["id"]
    link = _ok(bob.share(f"{folder}/sub", kind=3))
    # Without the share bit what is there stays, and Bob changes nothing more.
    _ok(alice.change(mine, permissions=1))
    assert str(s) in alice.list(path=folder, reshares="true")
    assert bob.change(s, permissions=1)[0] == 403
    assert bob.change(link["id"], note="x")[0] == 403
    assert str(link["id"]) in alice.list(path=f"{folder}/sub", reshares="true")
    assert alice.withdraw(mine) == 200
    left = alice.list(path=folder)
    assert set(left) == {str(s)} and left[str(s)]["uid_owner"] == alice.login
    assert not alice.list(path=f"{folder}/sub", reshares="true")
    got = _here(third.list(shared_with_me="true"), folder)
    assert set(got) == {str(s)} and got[str(s)]["uid_owner"] == alice.login


def test_giving_up_a_share_gives_up_what_was_passed_on(people, folder):
    alice, bob, third = people
    mine = _ok(alice.share(folder, bob, permissions=31))["id"]
    s = _ok(bob.share(folder, third, permissions=17))["id"]
    link = _ok(bob.share(folder, kind=3))["id"]
    # The recipient's own delete in the share sheet, not a stranger's.
    assert third.withdraw(mine) in (403, 404)
    assert bob.withdraw(mine) == 200
    assert not _here(bob.list(shared_with_me="true"), folder)
    left = alice.list(path=folder, reshares="true")
    assert left[str(s)]["uid_owner"] == alice.login and str(link) not in left
    # The files are still Alice's.
    assert alice.dav("GET", f"{folder}/f.txt").status_code == 200


def test_the_share_dialog_of_enoiko_offers_no_more_than_that(target, people, folder):
    """What Enoiko's own dialog asks: the roles somebody may give, the shares
    they made, and who may share on. None of it opens a way around the gate."""
    if target.get("target") != "enoiko":
        pytest.skip("Enoiko's own pages")
    alice, bob, third = people

    def signed_in(uid):
        cred = target["users"][uid]
        r = requests.post(f"{alice.base}/api/auth/login",
                          json={"username": cred["login"], "password": cred["password"]})
        assert r.status_code == 200, r.text
        s = requests.Session()
        s.headers["Authorization"] = f"Bearer {r.json()['access_token']}"
        return s, r.json()["user"]["full"]["user"]["id"]

    (owner, _), (me, bob_id), (_, third_id) = (signed_in(u) for u in (OWNER, BOB, THIRD))
    found = owner.get(f"{alice.base}/api/folders").json()
    item = None
    todo = [f["id"] for f in found]
    while todo and not item:
        here = todo.pop()
        for it in owner.get(f"{alice.base}/api/folders/{here}/resources").json()["items"]:
            if it["resource"]["name"] == folder.strip("/"):
                item = it["resource"]["id"]
    assert item, "the folder is not listed"
    sharing = f"{alice.base}/api/nextcloud/sharing"
    url, grants = f"{sharing}/folder/{item}", f"{alice.base}/api/grants"

    def give(who, to, role):
        return who.post(grants, json={"subject": {"type": "user", "id": to}, "role": role,
                                      "resource": {"type": "folder", "id": item}})

    # Nothing of it is Bob's yet.
    assert me.get(url).status_code == 404
    seen = owner.get(url).json()
    assert seen["manages"] and seen["roles"] == ["viewer", "editor", "owner"]
    r = give(owner, bob_id, "viewer")
    assert r.status_code in (200, 201), r.text
    his = r.json()["grants"][0]["id"]

    # He sees it and may not share it on, nor allow himself to.
    assert me.get(url).json() == {"manages": False, "roles": [], "grants": [], "may_share": []}
    assert give(me, third_id, "viewer").status_code >= 400
    assert me.put(f"{sharing}/{his}", json={"may_share": True}).status_code in (403, 404)
    assert me.get(url).json()["roles"] == []

    assert owner.put(f"{sharing}/{his}", json={"may_share": True}).status_code == 200
    assert owner.get(url).json()["may_share"] == [his]
    assert me.get(url).json()["roles"] == ["viewer"]
    # Holding the right to share on is no way to widen one's own share.
    assert me.put(f"{sharing}/{his}", json={"may_share": False}).status_code == 403
    assert give(me, bob_id, "editor").status_code >= 400
    assert give(me, third_id, "editor").status_code >= 400
    r = give(me, third_id, "viewer")
    assert r.status_code in (200, 201), r.text
    made = r.json()["grants"][0]["id"]
    seen = me.get(url).json()
    assert [g["id"] for g in seen["grants"]] == [made] and seen["may_share"] == []
    assert me.put(f"{sharing}/{made}", json={"may_share": True}).status_code == 200
    assert me.get(url).json()["may_share"] == [made]
    assert {g["id"] for g in owner.get(url).json()["grants"]} == {his, made}

    # Taken back: he keeps the folder, and can hand out nothing more.
    assert owner.put(f"{sharing}/{his}", json={"may_share": False}).status_code == 200
    assert me.get(url).json()["roles"] == []
    assert me.put(f"{sharing}/{made}", json={"may_share": True}).status_code >= 400
    assert requests.get(url).status_code == 401
