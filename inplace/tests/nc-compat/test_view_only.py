"""View-only shares: the share attribute ``permissions``/``download``.

A share made with ``download`` false is view-only: its recipient cannot
copy what is in it, cannot download it when the administrator turned
``shareapi_allow_view_without_download`` off, and cannot drop the
restriction by sharing it on (a reshare is view-only too and hides its
download, a link of it keeps ``hide_download``). Regression it would
catch: Enoiko ignored ``attributes`` altogether (Nextcloud's Behat sharing
suite, "download restrictions can not be dropped", "Cannot download a
file when it's shared view-only …", "Cannot copy a file …"). Runs
against the reference too.
"""

from __future__ import annotations

import json
import os
import subprocess
import uuid

import pytest
import requests

J = {"format": "json"}
SHARES = "/ocs/v2.php/apps/files_sharing/api/v1/shares"
CONFIG = "/ocs/v2.php/apps/provisioning_api/api/v1/config/apps/core/shareapi_allow_view_without_download"
OFF = [{"scope": "permissions", "key": "download", "value": False}]
PROPS = ('<?xml version="1.0"?><d:propfind xmlns:d="DAV:" xmlns:nc="http://nextcloud.org/ns">'
         "<d:prop><nc:share-attributes/></d:prop></d:propfind>")


@pytest.fixture(autouse=True)
def _fresh_rate_limit(target):
    if target.get("target") != "enoiko":
        container = os.environ.get("NC_REF_CONTAINER", "nc-compat-ref")
        subprocess.run(["docker", "exec", container, "php", "-r",
                        '(new PDO("sqlite:/var/www/html/data/nextcloud.db"))'
                        '->exec("DELETE FROM oc_ratelimit_entries");'],
                       check=True, capture_output=True)


def _session(target, uid):
    cred = target["users"][uid]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    s.headers.update({"OCS-APIRequest": "true"})
    return s


def _data(r):
    assert r.status_code == 200, r.text
    d = r.json()["ocs"]["data"]
    return d[0] if isinstance(d, list) else d


@pytest.fixture
def shared(target):
    """A file of Alice's, shared view-only with bob: (bob's path, share id)."""
    base = target["base_url"]
    alice, bob = _session(target, "Alice"), _session(target, "bob")
    uid, bob_uid = target["users"]["Alice"]["login"], target["users"]["bob"]["login"]
    name = f"vo-{uuid.uuid4().hex[:8]}.txt"
    url = f"{base}/remote.php/dav/files/{uid}/{name}"
    assert alice.put(url, data=b"secret").status_code in (201, 204)
    d = _data(alice.post(f"{base}{SHARES}", params=J, data={
        "path": f"/{name}", "shareType": 0, "shareWith": bob_uid, "permissions": 19,
        "attributes": json.dumps(OFF)}))
    assert json.loads(d["attributes"]) == OFF
    r = bob.get(f"{base}{SHARES}", params={**J, "shared_with_me": "true"})
    mine = [s for s in r.json()["ocs"]["data"] if s["id"] == d["id"]]
    assert len(mine) == 1 and json.loads(mine[0]["attributes"]) == OFF
    yield mine[0]["file_target"], d["id"]
    alice.delete(url)


def test_attributes_are_kept_as_given(target):
    base = target["base_url"]
    alice = _session(target, "Alice")
    uid, admin = target["users"]["Alice"]["login"], target["users"]["admin"]["login"]
    name = f"vo-{uuid.uuid4().hex[:8]}.txt"
    url = f"{base}/remote.php/dav/files/{uid}/{name}"
    assert alice.put(url, data=b"x").status_code in (201, 204)
    try:
        d = _data(alice.post(f"{base}{SHARES}", params=J, data={
            "path": f"/{name}", "shareType": 0, "shareWith": admin, "permissions": 17,
            "attributes": "[]"}))
        assert d["attributes"] == "[]" and d["hide_download"] == 0
        on = [{"scope": "permissions", "key": "download", "value": True}]
        d = _data(alice.put(f"{base}{SHARES}/{d['id']}", params=J,
                            data={"attributes": json.dumps(on)}))
        assert json.loads(d["attributes"]) == on
        d = _data(alice.post(f"{base}{SHARES}", params=J, data={"path": f"/{name}", "shareType": 3}))
        assert d["attributes"] is None
    finally:
        alice.delete(url)


def test_view_only_refuses_copy_and_download(target, shared):
    base = target["base_url"]
    bob = _session(target, "bob")
    admin = requests.Session()
    admin.auth = (target["users"]["admin"]["login"], target["users"]["admin"]["password"])
    admin.headers.update({"OCS-APIRequest": "true"})
    bob_uid = target["users"]["bob"]["login"]
    path, _ = shared
    url = f"{base}/remote.php/dav/files/{bob_uid}{path}"
    r = bob.request("PROPFIND", url, headers={"Depth": "0"}, data=PROPS)
    assert "<nc:share-attributes>[{&quot;scope&quot;:&quot;permissions&quot;" in r.text, r.text
    assert bob.get(url).status_code == 200
    copy = bob.request("COPY", url, headers={
        "Destination": f"{base}/remote.php/dav/files/{bob_uid}/copy-{uuid.uuid4().hex[:6]}.txt"})
    assert copy.status_code == 403
    assert "its download permission is disabled" in copy.text
    try:
        assert admin.post(f"{base}{CONFIG}", params=J, data={"value": "no"}).status_code == 200
        assert bob.get(url).status_code == 403
    finally:
        admin.delete(f"{base}{CONFIG}", params=J)
    assert bob.get(url).status_code == 200


def test_restriction_survives_resharing(target, shared):
    base = target["base_url"]
    bob = _session(target, "bob")
    admin = target["users"]["admin"]["login"]
    path, _ = shared
    asked = json.dumps([{"scope": "permissions", "key": "download", "value": True}])
    d = _data(bob.post(f"{base}{SHARES}", params=J, data={
        "path": path, "shareType": 0, "shareWith": admin, "permissions": 1, "attributes": asked}))
    assert json.loads(d["attributes"]) == OFF and d["hide_download"] == 1
    d = _data(bob.put(f"{base}{SHARES}/{d['id']}", params=J, data={"attributes": asked}))
    assert json.loads(d["attributes"]) == OFF
    link = _data(bob.post(f"{base}{SHARES}", params=J, data={"path": path, "shareType": 3}))
    assert link["hide_download"] == 1
    link = _data(bob.put(f"{base}{SHARES}/{link['id']}", params=J, data={"hideDownload": "false"}))
    assert link["hide_download"] == 1
