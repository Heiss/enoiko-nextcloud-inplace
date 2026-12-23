"""What a recipient may do with a share, bit by bit, like Nextcloud.

Regression it would catch: somebody a folder was shared with, all rights
given, got 403 on deleting in it, because upstream's editor may not delete;
and a share made with fewer bits allowed adding and moving away
(decision ``nc-share-rights.md``). Runs against the reference too.
"""

from __future__ import annotations

import re
import uuid

import pytest
import requests

OCS = {"OCS-APIRequest": "true"}
API = "/ocs/v2.php/apps/files_sharing/api/v1/shares"
NS = ('xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns" '
      'xmlns:ocs="http://open-collaboration-services.org/ns"')


class Tree:
    """The files of one account."""

    def __init__(self, target, login):
        cred = target["users"][login]
        self.base = target["base_url"]
        self.dav = f"{self.base}/remote.php/dav/files/{cred['login']}"
        self.s = requests.Session()
        self.s.auth = (cred["login"], cred["app_password"])
        self.s.headers.update(OCS)

    def ask(self, method, path, body=None, to=None, **headers):
        self.s.cookies.clear()
        if to:
            headers["Destination"] = self.dav + to
        return self.s.request(method, self.dav + path, data=body, headers=headers)

    def code(self, *a, **k):
        return self.ask(*a, **k).status_code

    def share(self, path, who, bits=None, kind="0"):
        self.s.cookies.clear()
        data = {"path": path, "shareType": kind, "shareWith": who}
        if bits is not None:
            data["permissions"] = bits
        return self.s.post(f"{self.base}{API}?format=json", data=data)

    def change(self, share, bits):
        self.s.cookies.clear()
        return self.s.put(f"{self.base}{API}/{share}?format=json", data={"permissions": bits})

    def letters(self, path):
        r = self.ask("PROPFIND", path, Depth="0", body=(
            f"<d:propfind {NS}><d:prop><oc:permissions/><ocs:share-permissions/></d:prop></d:propfind>"))
        assert r.status_code == 207, r.text
        return tuple(re.findall(r"permissions[^>]*>([^<]+)<", r.text))


@pytest.fixture
def alice(target):
    return Tree(target, "Alice")


@pytest.fixture
def bob(target):
    return Tree(target, "bob")


@pytest.fixture
def folder(alice):
    name = f"/rights-{uuid.uuid4().hex[:8]}"
    for d in (name, f"{name}/sub", f"{name}/old"):
        assert alice.code("MKCOL", d) == 201
    for f in "abcd":
        assert alice.code("PUT", f"{name}/{f}.txt", b"x") == 201
    yield name
    alice.ask("DELETE", name)


def _given(alice, bob, folder, bits):
    r = alice.share(folder, "bob", bits)
    assert r.status_code == 200, r.text
    d = r.json()["ocs"]["data"]
    assert d["permissions"] == bits
    return d["id"], d["file_target"]


# bits: letters of the folder, a folder in it and a file in it, then the
# answers to: delete a file, rename one, move one within, move one out,
# overwrite one, add one, add a folder, delete a folder.
ROWS = {
    31: ("SRGDNVCK", "SRGDNVCK", "SRGDNVW", 204, 201, 201, 201, 204, 201, 201, 204),
    15: ("SGDNVCK", "SGDNVCK", "SGDNVW", 204, 201, 201, 201, 204, 201, 201, 204),
    11: ("SGDNV", "SGDNV", "SGDNVW", 204, 201, 403, 201, 204, 403, 403, 204),
    7: ("SGDNVCK", "SGNVCK", "SGNVW", 403, 201, 403, 403, 204, 201, 201, 403),
    3: ("SGDNV", "SGNV", "SGNVW", 403, 201, 403, 403, 204, 403, 403, 403),
    5: ("SGDNCK", "SGCK", "SG", 403, 403, 403, 403, 403, 201, 201, 403),
    1: ("SGDN", "SG", "SG", 403, 403, 403, 403, 403, 403, 403, 403),
}


@pytest.mark.parametrize("bits", ROWS)
def test_what_a_recipient_may_do(alice, bob, folder, bits):
    _, at = _given(alice, bob, folder, bits)
    out = f"/out-{uuid.uuid4().hex[:8]}.txt"
    try:
        assert (
            bob.letters(at)[0], bob.letters(f"{at}/sub")[0], bob.letters(f"{at}/a.txt")[0],
            bob.code("DELETE", f"{at}/a.txt"),
            bob.code("MOVE", f"{at}/b.txt", to=f"{at}/b2.txt"),
            bob.code("MOVE", f"{at}/c.txt", to=f"{at}/sub/c.txt"),
            bob.code("MOVE", f"{at}/d.txt", to=out),
            bob.code("PUT", f"{at}/{'b2' if bits & 2 else 'b'}.txt", b"yy"),
            bob.code("PUT", f"{at}/new.txt", b"n"),
            bob.code("MKCOL", f"{at}/more"),
            bob.code("DELETE", f"{at}/old"),
        ) == ROWS[bits]
        assert bob.letters(at)[1] == str(bits)
        # What was deleted is gone for the owner, too, and nothing else.
        left = alice.ask("PROPFIND", folder, Depth="1").text
        assert ("/a.txt" in left, "/old/" in left) == ((False,) * 2 if bits & 8 else (True,) * 2)
        assert ("/d.txt" in left) == (not bits & 8)
    finally:
        bob.ask("DELETE", out)


def test_a_deleted_share_leaves_the_owners_folder(alice, bob, folder):
    """The right to delete is for what is in the folder."""
    _, at = _given(alice, bob, folder, 31)
    assert bob.code("DELETE", at) == 204
    assert bob.code("PROPFIND", at, Depth="0") == 404
    assert alice.code("GET", f"{folder}/a.txt") == 200


def test_changed_rights_count_at_once(alice, bob, folder):
    share, at = _given(alice, bob, folder, 1)
    assert bob.code("DELETE", f"{at}/a.txt") == 403
    r = alice.change(share, 15)
    assert (r.status_code, r.json()["ocs"]["data"]["permissions"]) == (200, 15)
    assert bob.code("DELETE", f"{at}/a.txt") == 204
    assert alice.change(share, 7).json()["ocs"]["data"]["permissions"] == 7
    assert bob.code("DELETE", f"{at}/b.txt") == 403
    for bits in (0, 4, 8):
        r = alice.change(share, bits)
        assert (r.status_code, r.json()["ocs"]["meta"]["message"]) == (
            403, "File share needs at least read permission.")


@pytest.mark.parametrize("asked, got", [(0, 1), (2, 3), (4, 5), (8, 9), (16, 17), (32, None)])
def test_bits_of_a_new_share(alice, folder, asked, got):
    r = alice.share(folder, "bob", asked)
    if got is None:
        assert (r.status_code, r.json()["ocs"]["meta"]["message"]) == (
            403, "Valid permissions are required for sharing")
    else:
        assert r.json()["ocs"]["data"]["permissions"] == got


def test_files_are_neither_added_to_nor_emptied(alice, bob, folder):
    r = alice.share(f"{folder}/a.txt", "bob", 31).json()["ocs"]["data"]
    assert r["permissions"] == 19
    assert bob.letters(r["file_target"]) == ("SRGDNVW", "19")


def test_nobody_passes_on_more_than_they_have(alice, bob, folder):
    _, at = _given(alice, bob, folder, 23)
    refusal = f'You cannot share "{at}" with more permission than you have yourself.'
    for bits in (31, 27, None):
        r = bob.share(at, "admin", bits)
        assert (r.status_code, r.json()["ocs"]["meta"]["message"]) == (403, refusal)
    r = bob.share(at, "admin", 23)
    assert r.json()["ocs"]["data"]["permissions"] == 23
    again = r.json()["ocs"]["data"]["id"]
    r = bob.change(again, 31)
    assert (r.status_code, r.json()["ocs"]["meta"]["message"]) == (403, refusal)
    r = bob.s.post(f"{bob.base}{API}?format=json",
                   data={"path": f"{at}/sub", "shareType": 3, "permissions": 15})
    assert (r.status_code, r.json()["ocs"]["meta"]["message"]) == (
        403, refusal.replace(at, f"{at}/sub"))
