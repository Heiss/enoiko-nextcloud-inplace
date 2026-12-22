"""A public link's download limit is set like with files_downloadlimit.

The share sheet of the web UI and of the mobile apps offers "Limit
downloads" when the capability says so, and talks to
``/ocs/v2.php/apps/files_downloadlimit/api/v1/{token}/limit``. Regression
it would catch: the API answered 404, so the option failed although Enoiko
can cap a link's downloads (decision ``nc-download-limit.md``). Runs
against the reference too.
"""

from __future__ import annotations

import uuid

import requests

OCS = {"OCS-APIRequest": "true"}
API = "/ocs/v2.php/apps/files_downloadlimit/api/v1"


def _session(target, uid):
    cred = target["users"][uid]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    return s


def _data(r):
    return r.json()["ocs"]["data"]


def test_limit_round_trip(target):
    base = target["base_url"]
    bob, alice = _session(target, "bob"), _session(target, "Alice")
    name = f"dl-{uuid.uuid4().hex[:8]}.txt"
    assert bob.put(f"{base}/remote.php/dav/files/bob/{name}", data=b"hello").status_code == 201
    r = bob.post(f"{base}/ocs/v2.php/apps/files_sharing/api/v1/shares?format=json",
                 headers=OCS, data={"path": f"/{name}", "shareType": 3})
    assert r.status_code == 200, r.text
    token = _data(r)["token"]
    url = f"{base}{API}/{token}/limit?format=json"

    r = bob.get(url, headers=OCS)
    assert r.status_code == 200 and _data(r) == {"limit": None, "count": None}
    r = bob.put(url, headers=OCS, data={"limit": 2})
    assert r.status_code == 200 and _data(r) == []
    assert _data(bob.get(url, headers=OCS)) == {"limit": 2, "count": 0}

    assert bob.put(url, headers=OCS, data={"limit": 0}).status_code == 400
    assert bob.put(url, headers=OCS, data={"limit": "x"}).status_code == 400
    # Not Alice's link, and no link at all: the same 404.
    r = alice.get(url, headers=OCS)
    assert r.status_code == 404 and r.json()["ocs"]["meta"]["message"] == "Unknown share"
    assert alice.put(url, headers=OCS, data={"limit": 5}).status_code == 404
    r = bob.put(f"{base}{API}/nonexist{uuid.uuid4().hex[:6]}/limit?format=json",
                headers=OCS, data={"limit": 3})
    assert r.status_code == 404

    assert bob.delete(url, headers=OCS).status_code == 200
    assert _data(bob.get(url, headers=OCS)) == {"limit": None, "count": None}
    bob.request("DELETE", f"{base}/remote.php/dav/files/bob/{name}")


def test_capability(target):
    s = _session(target, "bob")
    r = s.get(f"{target['base_url']}/ocs/v2.php/cloud/capabilities?format=json", headers=OCS)
    assert _data(r)["capabilities"]["downloadlimit"] == {"enabled": True, "default-limit": -1}
