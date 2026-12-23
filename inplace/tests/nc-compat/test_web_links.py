"""Nextcloud's web addresses of files and folders lead into the web client
(decision ``nc-web-links.md``).

Regression it would catch: ``/index.php/f/<id>`` (internal links, the
desktop client's "Open in browser", the iOS app's copied link) and
``/apps/files/?dir=`` (the activity stream's folder links) answered 404,
so every bookmark a user kept from Nextcloud broke with the move. Nextcloud
answers them with its own Files page, so the redirects and the lookup are
pinned on Enoiko only.
"""

from __future__ import annotations

import re
import uuid

import pytest
import requests


@pytest.fixture
def enoiko(target):
    if target.get("target") != "enoiko":
        pytest.skip("Nextcloud answers these with its own Files page")
    return target


def _dav(target):
    u = target["users"]["Alice"]
    s = requests.Session()
    s.auth = (u["login"], u["app_password"])
    return s, f"{target['base_url']}/remote.php/dav/files/{u['login']}"


def _fileid(s, url):
    r = s.request("PROPFIND", url, headers={"Depth": "0"},
                  data='<d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">'
                       '<d:prop><oc:fileid/></d:prop></d:propfind>')
    return int(re.search(r"fileid>(\d+)<", r.text).group(1))


def test_the_addresses_redirect_to_the_open_page(enoiko):
    base = enoiko["base_url"]
    for path, want in [
        ("/index.php/f/42", "/nextcloud/open?fileid=42&openfile=true"),
        ("/f/42", "/nextcloud/open?fileid=42&openfile=true"),
        ("/index.php/apps/files/?dir=/Docs&fileid=7", "/nextcloud/open?fileid=7&dir=%2FDocs"),
        ("/apps/files/?dir=/Docs", "/nextcloud/open?dir=%2FDocs"),
        ("/index.php/apps/files/files/9?dir=/Docs&openfile=true",
         "/nextcloud/open?fileid=9&dir=%2FDocs&openfile=true"),
    ]:
        r = requests.get(f"{base}{path}", allow_redirects=False)
        assert r.status_code in (302, 303, 307), (path, r.status_code)
        assert r.headers["location"].endswith(want), (path, r.headers["location"])


def test_locate_finds_files_and_folders_the_caller_may_see(enoiko):
    base = enoiko["base_url"]
    s, dav = _dav(enoiko)
    tag = uuid.uuid4().hex[:8]
    assert s.request("MKCOL", f"{dav}/web-{tag}").status_code == 201
    assert s.put(f"{dav}/web-{tag}/a.txt", data=b"x").status_code == 201
    folder, file = _fileid(s, f"{dav}/web-{tag}"), _fileid(s, f"{dav}/web-{tag}/a.txt")
    alice, bob = enoiko["users"]["Alice"], enoiko["users"]["bob"]
    try:
        web = requests.Session()
        r = web.post(f"{base}/api/auth/login", json={"username": alice["login"], "password": alice["password"]})
        assert r.status_code == 200, r.text
        loc = lambda **q: web.get(f"{base}/api/auth/nextcloud/locate", params=q)

        f = loc(fileid=folder)
        assert f.status_code == 200 and "file_id" not in f.json(), f.text
        r = loc(fileid=file)
        assert r.status_code == 200
        assert r.json()["folder_id"] == f.json()["folder_id"] and r.json()["file_id"]
        # A path, as the activity stream links it.
        r = loc(dir=f"/web-{tag}")
        assert r.status_code == 200 and r.json() == f.json(), r.text
        assert loc(fileid=999999999).status_code == 404
        assert loc(dir="/does-not-exist").status_code == 404

        other = requests.Session()
        r = other.post(f"{base}/api/auth/login", json={"username": bob["login"], "password": bob["password"]})
        assert r.status_code == 200, r.text
        # Someone else's file is not found, not refused.
        r = other.get(f"{base}/api/auth/nextcloud/locate", params={"fileid": file})
        assert r.status_code == 404, r.text
        assert requests.get(f"{base}/api/auth/nextcloud/locate", params={"fileid": file}).status_code == 401
    finally:
        s.delete(f"{dav}/web-{tag}")


def test_avatar_addresses(target):
    """The dark variant and the addresses without ``index.php`` answer like
    the plain one. Regression it would catch: they were 404, so the apps in
    dark mode and the web client fell back to initials."""
    u = target["users"]["Alice"]
    s = requests.Session()
    s.auth = (u["login"], u["app_password"])
    for path in ("/index.php/avatar/{u}/64", "/index.php/avatar/{u}/64/dark",
                 "/avatar/{u}/64", "/avatar/{u}/64/dark"):
        r = s.get(target["base_url"] + path.format(u=u["login"]))
        assert r.status_code == 200, (path, r.status_code)
        assert r.headers["content-type"].startswith("image/"), (path, r.headers["content-type"])
