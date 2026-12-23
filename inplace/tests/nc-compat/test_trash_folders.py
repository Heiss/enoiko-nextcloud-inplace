"""Opening a deleted folder, and taking one thing out of it, like Nextcloud.

Regression it would catch: PROPFIND on a deleted folder answered 405 and
restoring a file from it 500, so the clients' trash showed the folder and
nothing in it (decision ``nc-trash-bin.md``). Found by Nextcloud's Behat
suites. Runs against the reference too.
"""

from __future__ import annotations

import uuid
from urllib.parse import unquote
from xml.etree import ElementTree as ET

import pytest
import requests

D, OC, NC = "{DAV:}", "{http://owncloud.org/ns}", "{http://nextcloud.org/ns}"
PROPS = """<d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns" xmlns:nc="http://nextcloud.org/ns">
<d:prop><d:resourcetype/><d:getcontentlength/><d:displayname/><oc:size/><oc:permissions/><oc:fileid/>
<nc:trashbin-filename/><nc:trashbin-original-location/><nc:trashbin-deletion-time/>
<nc:trashbin-deleted-by-id/></d:prop></d:propfind>"""


class Account:
    def __init__(self, target, login="Alice"):
        cred = target["users"][login]
        self.base, self.uid = target["base_url"], cred["login"]
        self.s = requests.Session()
        self.s.auth = (cred["login"], cred["app_password"])
        self.files = f"/remote.php/dav/files/{self.uid}"
        self.bin = f"/remote.php/dav/trashbin/{self.uid}"

    def ask(self, method, path, body=None, to=None, **headers):
        self.s.cookies.clear()
        if to:
            headers["Destination"] = self.base + to
        return self.s.request(method, self.base + path, data=body, headers=headers)

    def ls(self, path, depth="1"):
        r = self.ask("PROPFIND", path, PROPS, Depth=depth)
        assert r.status_code == 207, r.text
        out = {}
        for e in ET.fromstring(r.content):
            ok = next(p for p in e.iter(D + "propstat") if " 200 " in p.findtext(D + "status"))
            out[unquote(e.findtext(D + "href"))] = {p.tag: p for p in ok.find(D + "prop")}
        return out

    def names(self, path):
        return sorted(h.rstrip("/").rsplit("/", 1)[1] for h in list(self.ls(path))[1:])

    def trashed(self, name):
        """The address of the newest item called ``name``."""
        found = [h for h in self.ls(f"{self.bin}/trash") if f"/{name}.d" in h]
        return max(found).rstrip("/")


@pytest.fixture
def me(target):
    return Account(target)


@pytest.fixture
def gone(me):
    """A deleted folder with two files, a folder and a file in that."""
    name = f"gone-{uuid.uuid4().hex[:8]}"
    top = f"{me.files}/{name}"
    for d in ("", "/sub", "/sub/deep"):
        assert me.ask("MKCOL", top + d).status_code == 201
    for f, body in (("one", b"hello"), ("two", b"xx"), ("sub/three", b"333")):
        assert me.ask("PUT", f"{top}/{f}-{name}.txt", body).status_code == 201
    assert me.ask("DELETE", top).status_code == 204
    yield name, me.trashed(name)
    for left in me.names(me.files):
        if name in left:
            me.ask("DELETE", f"{me.files}/{left}")


def test_a_deleted_folder_can_be_opened(me, gone):
    name, at = gone
    seen = me.ls(at)
    one = f"{at}/one-{name}.txt"
    assert set(seen) == {f"{at}/", f"{at}/sub/", one, f"{at}/two-{name}.txt"}
    text = {k: v.text for k, v in seen[one].items()}
    assert (text[D + "getcontentlength"], text[OC + "size"], text[OC + "permissions"]) == ("5", "5", "GD")
    assert (text[D + "displayname"], text[NC + "trashbin-filename"]) == (f"one-{name}.txt",) * 2
    assert text[NC + "trashbin-original-location"] == f"{name}/one-{name}.txt"
    assert text[NC + "trashbin-deletion-time"] == at.rsplit(".d", 1)[1]
    assert text[NC + "trashbin-deleted-by-id"] == me.uid
    assert text[OC + "fileid"].isdigit()
    assert seen[f"{at}/"][OC + "size"].text == "10"
    assert seen[f"{at}/sub/"][D + "resourcetype"].find(D + "collection") is not None
    assert me.names(f"{at}/sub") == ["deep", f"three-{name}.txt"]
    assert list(me.ls(f"{at}/sub", "0")) == [f"{at}/sub/"]
    assert me.ask("PROPFIND", f"{at}/nope", PROPS).status_code == 404
    assert me.ask("PROPFIND", f"{at}9", PROPS).status_code == 404


def test_deleted_files_can_be_read(me, gone):
    name, at = gone
    r = me.ask("GET", f"{at}/sub/three-{name}.txt")
    assert (r.status_code, r.content) == (200, b"333")
    assert me.ask("PUT", f"{me.files}/solo-{name}.txt", b"solo").status_code == 201
    assert me.ask("DELETE", f"{me.files}/solo-{name}.txt").status_code == 204
    alone = me.trashed(f"solo-{name}.txt")
    assert me.ask("GET", alone).content == b"solo"
    assert me.ask("HEAD", alone).headers["Content-Length"] == "4"
    assert list(me.ls(alone, "0")) == [alone]
    for method in ("PUT", "MKCOL"):
        assert me.ask(method, f"{at}/new", None).status_code == 403


def test_one_file_comes_back_and_the_rest_stays(me, gone):
    name, at = gone
    back = f"{me.bin}/restore/"
    three = f"three-{name}.txt"
    assert me.ask("MOVE", f"{at}/sub/{three}", to=back + three).status_code == 201
    assert me.ask("GET", f"{me.files}/{three}").content == b"333"
    assert me.names(f"{at}/sub") == ["deep"]
    assert me.names(at) == sorted([f"one-{name}.txt", "sub", f"two-{name}.txt"])
    assert me.ask("MOVE", f"{at}/sub/{three}", to=back + three).status_code == 404
    # What is left comes back as a whole.
    assert me.ask("MOVE", at, to=back + name).status_code == 201
    assert me.names(f"{me.files}/{name}") == sorted([f"one-{name}.txt", "sub", f"two-{name}.txt"])
    assert me.names(f"{me.files}/{name}/sub") == ["deep"]


def test_a_taken_name_is_kept_apart(me, gone):
    name, at = gone
    one = f"one-{name}"
    assert me.ask("PUT", f"{me.files}/{one}.txt", b"live").status_code == 201
    assert me.ask("MOVE", f"{at}/{one}.txt", to=f"{me.bin}/restore/{one}.txt").status_code == 201
    assert me.ask("GET", f"{me.files}/{one}.txt").content == b"live"
    assert me.ask("GET", f"{me.files}/{one} (restored).txt").content == b"hello"


def test_a_folder_in_it_comes_back(me, gone):
    name, at = gone
    # Under a name of its own, which other tests do not use in the root.
    assert me.ask("MOVE", f"{at}/sub", to=f"{me.bin}/restore/sub").status_code == 201
    root = [n for n in me.names(me.files) if n.startswith("sub")]
    here = [n for n in root if f"three-{name}.txt" in me.names(f"{me.files}/{n}")]
    assert len(here) == 1
    assert me.names(f"{me.files}/{here[0]}") == ["deep", f"three-{name}.txt"]
    assert me.ask("DELETE", f"{me.files}/{here[0]}").status_code == 204


def test_one_file_is_deleted_for_good(me, gone):
    name, at = gone
    assert me.ask("DELETE", f"{at}/one-{name}.txt").status_code == 204
    assert me.names(at) == sorted(["sub", f"two-{name}.txt"])
    assert not [h for h in me.ls(f"{me.bin}/trash") if f"/one-{name}" in h]


def test_nobody_else_gets_in(target, gone):
    _, at = gone
    bob = Account(target, "bob")
    assert bob.ask("PROPFIND", at, PROPS).status_code in (401, 403, 404)
    theirs = at.replace("/trashbin/Alice/", "/trashbin/bob/")
    assert bob.ask("PROPFIND", theirs, PROPS).status_code == 404
    assert bob.ask("DELETE", f"{theirs}/sub").status_code == 404
