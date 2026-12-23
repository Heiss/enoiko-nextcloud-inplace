"""Links to files by Nextcloud's file number, and reminders in Enoiko's own
web interface.

Gap it closes: "Copy internal link" gives `/f/<file id>`, and mails, chats and
bookmarks are full of them and of `/apps/files/…`; Enoiko answered 404 to all
but its own addresses. The page at `/f/` is the web interface's, which this
suite does not have; the redirects to it and what it asks are pinned here.
"""

from __future__ import annotations

import re

import pytest
import requests

@pytest.fixture
def base(target):
    if target["target"] == "nextcloud":
        pytest.skip("Nextcloud has these pages itself")
    return target["base_url"]


def dav(target, uid):
    cred = target["users"][uid]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    s.headers.update({"OCS-APIRequest": "true", "Accept": "application/json"})
    s.dav = f"{target['base_url']}/remote.php/dav/files/{cred['login']}"
    return s


def fileid(s, path):
    r = s.request("PROPFIND", f"{s.dav}/{path}", headers={"Depth": "0"}, data=(
        '<d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">'
        "<d:prop><oc:fileid/></d:prop></d:propfind>"))
    return int(re.search(r"fileid>(\d+)<", r.text).group(1))


@pytest.mark.parametrize("asked, page", [
    ("/index.php/f/162", "/f/162"),
    ("/apps/files/files/162?dir=/Documents&openfile=true", "/f/162"),
    ("/index.php/apps/files/files/162", "/f/162"),
    ("/apps/files/?fileid=162", "/f/162"),
    ("/apps/files/?dir=/Documents", "/f/dir?dir=%2FDocuments"),
    ("/apps/files", "/files"),
    ("/apps/files/", "/files"),
    ("/apps/files/favorites", "/favorites"),
    ("/apps/files/trashbin", "/trash"),
])
def test_nextclouds_addresses_lead_to_enoikos_pages(base, asked, page):
    r = requests.get(base + asked, allow_redirects=False)
    assert r.status_code == 307
    assert r.headers["Location"] == page


def web(base, target, uid):
    """Signed in as the web interface is."""
    cred = target["users"][uid]
    r = requests.post(f"{base}/api/auth/login",
                      json={"username": cred["login"], "password": cred["password"]})
    assert r.status_code == 200, r.text
    s = requests.Session()
    s.headers["Authorization"] = f"Bearer {r.json()['access_token']}"
    s.api = f"{base}/api/nextcloud"
    return s


@pytest.fixture
def tree(base, target):
    """alice's folder with one file, and the numbers of both."""
    alice = dav(target, "Alice")
    alice.delete(f"{alice.dav}/pin-link")
    assert alice.request("MKCOL", f"{alice.dav}/pin-link").status_code == 201
    assert alice.put(f"{alice.dav}/pin-link/a b.txt", data=b"x").status_code == 201
    yield alice, fileid(alice, "pin-link"), fileid(alice, "pin-link/a b.txt")
    alice.delete(f"{alice.dav}/pin-link")


def test_a_number_or_a_path_finds_the_folder_and_the_file(base, target, tree):
    s = web(base, target, "Alice")
    _, folder, file = tree
    of_folder = s.get(f"{s.api}/files/{folder}").json()
    assert of_folder["folder_id"] and not of_folder.get("file_id")
    of_file = s.get(f"{s.api}/files/{file}").json()
    assert of_file["folder_id"] == of_folder["folder_id"] and of_file["file_id"]
    for path in ("/pin-link", "pin-link/"):
        assert s.get(f"{s.api}/files", params={"dir": path}).json() == of_folder
    # A file is not a folder, and nobody climbs out of the tree.
    for path in ("/pin-link/a b.txt", "/nowhere", "/pin-link/../.."):
        assert s.get(f"{s.api}/files", params={"dir": path}).status_code in (400, 404)
    assert s.get(f"{s.api}/files/999999999").status_code == 404
    assert requests.get(f"{s.api}/files/{file}").status_code == 401


def test_a_link_shows_others_only_what_they_may_see(base, target, tree):
    alice, folder, file = tree
    s = web(base, target, "bob")
    for url in (f"{s.api}/files/{file}", f"{s.api}/files/{folder}"):
        assert s.get(url).status_code == 404
    ocs = f"{base}/ocs/v2.php/apps/files_sharing/api/v1/shares"
    bob = target["users"]["bob"]["login"]

    # The file alone: its folder stays alice's secret.
    r = alice.post(ocs, data={"path": "/pin-link/a b.txt", "shareType": 0, "shareWith": bob})
    assert r.status_code == 200, r.text
    got = s.get(f"{s.api}/files/{file}").json()
    assert got["file_id"] and not got.get("folder_id")
    assert s.get(f"{s.api}/files/{folder}").status_code == 404

    # The folder: by its number, and by where it is in bob's tree.
    r = alice.post(ocs, data={"path": "/pin-link", "shareType": 0, "shareWith": bob})
    assert r.status_code == 200, r.text
    got = s.get(f"{s.api}/files/{folder}").json()
    assert got["folder_id"] == s.get(f"{s.api}/files/{file}").json()["folder_id"]
    assert s.get(f"{s.api}/files", params={"dir": "/pin-link"}).json() == got


def test_reminders_of_the_web_interface_are_those_of_the_apps(base, target, tree):
    alice, folder, file = tree
    s = web(base, target, "Alice")
    ids = s.get(f"{s.api}/files/{file}").json()
    ocs = f"{base}/ocs/v2.php/apps/files_reminders/api/v1"
    for kind, uuid, number in (("file", ids["file_id"], file), ("folder", ids["folder_id"], folder)):
        url = f"{s.api}/reminders/{kind}/{uuid}"
        assert s.get(url).json().get("due_at") is None
        assert s.put(url, json={"due_at": "2001-01-01T00:00:00Z"}).status_code == 400
        assert s.put(url, json={"due_at": "2099-01-02T03:04:05Z"}).status_code == 200
        assert s.get(url).json()["due_at"] == "2099-01-02T03:04:05Z"
        app = alice.get(f"{ocs}/{number}").json()["ocs"]["data"]
        assert app == {"dueDate": "2099-01-02T03:04:05+00:00"}
        assert s.delete(url).status_code == 204
        assert alice.get(f"{ocs}/{number}").json()["ocs"]["data"] == {"dueDate": None}

        # Who may not see it may not learn of it either.
        other = web(base, target, "bob")
        assert other.get(url.replace(s.api, other.api)).status_code == 404
        assert other.put(url, json={"due_at": "2099-01-02T03:04:05Z"}).status_code == 404
