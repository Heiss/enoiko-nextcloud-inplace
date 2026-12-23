"""The files changed or commented on last are recommended.

Regression it would catch: the list was always empty, and the widget of
that name, the first of Nextcloud's own layout, was missing (decision
``nc-recommendations.md``). Runs against the reference too, which also names
folders: those are left out of the comparison.
"""

from __future__ import annotations

import time
import uuid

import pytest

from test_direct_editing import _session

LIST = "/ocs/v2.php/apps/recommendations/api/v1/recommendations"
WIDGET = "/ocs/v2.php/apps/dashboard/api/v1/widget-items"
FIELDS = {"id", "timestamp", "name", "directory", "extension", "mimeType", "hasPreview", "reason"}


def _data(r):
    assert r.status_code == 200, r.text
    return r.json()["ocs"]["data"]


class Account:
    def __init__(self, target, uid):
        self.s = _session(target, uid)
        self.base = target["base_url"]
        self.login = target["users"][uid]["login"]
        self.files = f"{self.base}/remote.php/dav/files/{self.login}"

    def dav(self, method, path, **kw):
        r = self.s.request(method, f"{self.files}{path}", params={"format": None}, **kw)
        assert r.status_code in (201, 204, 207), r.text
        return r

    def list(self, suffix=""):
        d = _data(self.s.get(self.base + LIST + suffix))
        assert d["enabled"] is True and len(d["recommendations"]) <= 7
        return d["recommendations"]


@pytest.fixture()
def accounts(target):
    alice, bob = Account(target, "Alice"), Account(target, "bob")
    top = f"/rec-{uuid.uuid4().hex[:8]}"
    alice.dav("MKCOL", top)
    yield alice, bob, top
    alice.dav("DELETE", top)


def test_the_newest_files(accounts):
    alice, bob, top = accounts
    now = int(time.time())
    for path in ("/in", "/.hid"):
        alice.dav("MKCOL", top + path)
    alice.dav("PUT", f"{top}/old.txt", data=b"old", headers={"X-OC-Mtime": str(now - 9_000_000)})
    alice.dav("PUT", f"{top}/.dot.txt", data=b"x", headers={"X-OC-Mtime": str(now + 600)})
    alice.dav("PUT", f"{top}/.hid/x.txt", data=b"x", headers={"X-OC-Mtime": str(now + 600)})
    r = alice.dav("PUT", f"{top}/in/new.txt", data=b"new", headers={"X-OC-Mtime": str(now + 500)})
    number = r.headers["OC-FileId"][:8].lstrip("0")

    for suffix in ("", "/always"):
        first = next(f for f in alice.list(suffix) if f["mimeType"] != "httpd/unix-directory")
        assert set(first) == FIELDS
        assert first == {"id": number, "timestamp": now + 500, "name": "new.txt",
                         "directory": f"{top}/in", "extension": "txt", "mimeType": "text/plain",
                         "hasPreview": True, "reason": "recently-edited"}
    assert not {f["name"] for f in alice.list()} & {".dot.txt", "x.txt"}

    # A comment brings an old file back.
    old = alice.dav("PROPFIND", f"{top}/old.txt", headers={"Depth": "0"}, data=(
        '<d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns"><d:prop><oc:fileid/>'
        '</d:prop></d:propfind>')).text.split("<oc:fileid>")[1].split("<")[0]
    r = alice.s.post(f"{alice.base}/remote.php/dav/comments/files/{old}/", params={"format": None},
                     json={"actorType": "users", "verb": "comment", "message": "hi"})
    assert r.status_code == 201, r.text
    # Newer files of the other tests may stand before it, up to the seventh.
    names = {f["name"]: f for f in alice.list()}
    assert names["old.txt"]["reason"] == "recently-commented"
    assert names["old.txt"]["timestamp"] >= now - 5

    # In a folder shared with someone, below the name it has there.
    assert "new.txt" not in {f["name"] for f in bob.list()}
    _data(alice.s.post(f"{alice.base}/ocs/v2.php/apps/files_sharing/api/v1/shares",
                       data={"path": top, "shareType": 0, "shareWith": bob.login, "permissions": 1}))
    shared = {f["name"]: f for f in bob.list()}
    assert shared["new.txt"]["directory"] == f"{top}/in"
    assert shared["new.txt"]["id"] == number
    assert "old.txt" in shared
    assert not set(shared) & {".dot.txt", "x.txt"}


def test_a_file_shared_alone(accounts):
    alice, bob, top = accounts
    now = int(time.time())
    name = f"one-{uuid.uuid4().hex[:8]}.md"
    alice.dav("PUT", f"{top}/{name}", data=b"new", headers={"X-OC-Mtime": str(now + 700)})
    _data(alice.s.post(f"{alice.base}/ocs/v2.php/apps/files_sharing/api/v1/shares",
                       data={"path": f"{top}/{name}", "shareType": 0, "shareWith": bob.login}))
    f = next(f for f in bob.list() if f["name"] == name)
    assert (f["directory"], f["mimeType"]) == ("/", "text/markdown")


def test_the_widget(accounts):
    alice, _, top = accounts
    now = int(time.time())
    alice.dav("PUT", f"{top}/w.txt", data=b"w", headers={"X-OC-Mtime": str(now + 800)})
    widget = _data(alice.s.get(f"{alice.base}/ocs/v2.php/apps/dashboard/api/v1/widgets"))["recommendations"]
    assert widget["title"] == "Recommended files" and widget["item_api_versions"] == [1]
    assert widget["widget_url"] is None and "buttons" not in widget

    def items(**params):
        return _data(alice.s.get(alice.base + WIDGET,
                                 params={"widgets[]": "recommendations", **params}))["recommendations"]

    first = next(i for i in items() if i["title"] == "w.txt")
    assert first["subtitle"] == "" and first["sinceId"] == str(now + 800)
    assert "/f/" in first["link"] and "preview" in first["iconUrl"]
    assert len(items(limit=1)) == 1
    # Version 2 of the items does not know it.
    v2 = _data(alice.s.get(f"{alice.base}/ocs/v2.php/apps/dashboard/api/v2/widget-items",
                           params={"widgets[]": "recommendations"}))
    assert not v2 or "recommendations" not in v2
