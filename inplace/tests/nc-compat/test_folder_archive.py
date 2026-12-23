"""A folder is downloaded as one ZIP file.

Regression it would catch: an empty answer to the request behind
Nextcloud's "Download" on a folder (decision ``nc-folder-archive.md``).
Runs against the reference too.
"""

from __future__ import annotations

import io
import json
import uuid
import zipfile

import pytest
import requests

ZIP = {"Accept": "application/zip"}


@pytest.fixture
def folder(target):
    cred = target["users"]["Alice"]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    s.base = target["base_url"]
    s.name = f"zip {uuid.uuid4().hex[:8]}"
    s.url = f"{s.base}/remote.php/dav/files/Alice/{s.name}"
    s.request("MKCOL", s.url)
    s.request("MKCOL", f"{s.url}/ü")
    s.request("MKCOL", f"{s.url}/ü/empty")
    s.put(f"{s.url}/a & b.txt", data=b"aaa")
    s.put(f"{s.url}/ü/c.txt", data=b"c" * 300_000)
    yield s
    s.delete(s.url)


def _contents(r):
    assert r.status_code == 200, r.text[:300]
    assert r.headers["Content-Type"] == "application/zip"
    z = zipfile.ZipFile(io.BytesIO(r.content))
    assert z.testzip() is None
    return {i.filename: z.read(i) for i in z.infolist()}


def _all(name):
    return {f"{name}/": b"", f"{name}/a & b.txt": b"aaa", f"{name}/ü/": b"",
            f"{name}/ü/empty/": b"", f"{name}/ü/c.txt": b"c" * 300_000}


def test_a_folder(folder):
    r = folder.get(folder.url, headers=ZIP)
    assert _contents(r) == _all(folder.name)
    shown = folder.name.replace(" ", "%20")
    assert r.headers["Content-Disposition"] == \
        f"attachment; filename*=UTF-8''{shown}.zip; filename=\"{shown}.zip\""
    assert _contents(folder.get(f"{folder.url}/?accept=zip")) == _all(folder.name)
    old = f"{folder.base}/remote.php/webdav/{folder.name}?accept=zip"
    assert _contents(folder.get(old)) == _all(folder.name)


def test_some_of_it(folder):
    some = _contents(folder.get(folder.url, params={
        "accept": "zip", "files": json.dumps(["a & b.txt", "ü"])}))
    assert set(some) == {"a & b.txt", "ü/", "ü/empty/", "ü/c.txt"}
    one = _contents(folder.get(folder.url, headers={**ZIP, "X-NC-Files": "a & b.txt"}))
    assert one == {"a & b.txt": b"aaa"}
    r = folder.get(folder.url, params={"accept": "zip", "files": '["no"]'})
    assert r.status_code == 404


def test_from_the_top(folder):
    root = f"{folder.base}/remote.php/dav/files/Alice/"
    r = folder.get(root, params={"accept": "zip", "files": json.dumps([folder.name])})
    assert _contents(r) == _all(folder.name)
    assert 'filename="download.zip"' in r.headers["Content-Disposition"]


def test_nobody_asked_for_an_archive(folder):
    for accept in (None, "*/*", "text/html, application/zip;q=0.9"):
        r = folder.get(folder.url, headers={"Accept": accept})
        assert r.headers.get("Content-Type") != "application/zip"
    r = folder.get(f"{folder.url}/a & b.txt", headers=ZIP)
    assert r.content == b"aaa"


def test_through_a_public_link(folder):
    r = folder.post(
        f"{folder.base}/ocs/v2.php/apps/files_sharing/api/v1/shares?format=json",
        data={"path": f"/{folder.name}", "shareType": 3}, headers={"OCS-APIRequest": "true"})
    token = r.json()["ocs"]["data"]["token"]
    url = f"{folder.base}/public.php/dav/files/{token}"
    r = requests.get(f"{url}/?accept=zip")
    assert _contents(r) == _all(folder.name)
    below = _contents(requests.get(f"{url}/ü?accept=zip"))
    assert set(below) == {"ü/", "ü/empty/", "ü/c.txt"}
