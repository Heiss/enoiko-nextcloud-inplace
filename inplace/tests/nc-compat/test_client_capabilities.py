"""Capability keys the official apps read before using a feature.

Regressions it would catch: push served but ``notifications.push`` not
advertised, so the phone apps never registered a device; the theming
colours the apps tint themselves with missing; parallel chunk uploads
advertised but not assembling. Runs against the reference too.
"""

from __future__ import annotations

import concurrent.futures as cf
import os
import uuid

import requests


def _caps(target):
    cred = target["users"]["Alice"]
    r = requests.get(
        f"{target['base_url']}/ocs/v2.php/cloud/capabilities",
        auth=(cred["login"], cred["app_password"]),
        headers={"OCS-APIRequest": "true"},
        params={"format": "json"},
    )
    return r.json()["ocs"]["data"]["capabilities"]


def test_notifications_and_theming(target):
    caps = _caps(target)
    n = caps["notifications"]
    assert {"devices", "object-data", "delete"} <= set(n["push"])
    assert {"list", "get", "delete", "delete-all", "rich-strings", "action-web", "exists"} <= set(
        n["ocs-endpoints"]
    )
    t = caps["theming"]
    for key in ("primaryColor", "backgroundColor", "background-text", "color", "color-text"):
        assert t[key].startswith("#"), key
    assert t["inverted"] is False and t["enabledThemes"] == ["default"]
    # Nextcloud's default colour, so the apps look as before the move.
    # Regression it caught: upstream's own blue (#0082c9) was answered.
    for key in ("color", "primaryColor", "color-element", "defaultPrimaryColor"):
        assert t[key] == "#00679e", (key, t[key])


def test_parallel_chunks(target):
    caps = _caps(target)
    assert caps["files"]["chunked_upload"]["max_parallel_count"] == 5
    cred = target["users"]["Alice"]
    auth = (cred["login"], cred["app_password"])
    base, login = target["base_url"], cred["login"]
    tag = uuid.uuid4().hex[:8]
    up = f"{base}/remote.php/dav/uploads/{login}/par-{tag}"
    dest = f"{base}/remote.php/dav/files/{login}/par-{tag}.bin"
    # Small chunks: a big file would stay in the trash and move Alice's
    # quota figures, which test_diff compares.
    data = os.urandom(5 * 10240)
    h = {"Destination": dest, "OC-Total-Length": str(len(data))}
    assert requests.request("MKCOL", up, auth=auth, headers={"Destination": dest}).status_code == 201

    def put(i):
        part = data[i * 10240 : (i + 1) * 10240]
        return requests.put(f"{up}/{i + 1:05d}", data=part, auth=auth, headers=h).status_code

    try:
        with cf.ThreadPoolExecutor(5) as ex:
            assert set(ex.map(put, range(5))) <= {201, 204}
        assert requests.request("MOVE", f"{up}/.file", auth=auth, headers=h).status_code in (201, 204)
        assert requests.get(dest, auth=auth).content == data
    finally:
        requests.delete(dest, auth=auth)
