"""A migrated account shows its Nextcloud display name everywhere.

The differential scenarios cover this inside larger answers; this pins the
three places clients read it on their own. Regression it caught: Enoiko has
no display names, so OCS ``cloud/user``, the DAV principal and
``oc:owner-display-name`` all showed the uid (``Alice``) where Nextcloud
shows ``Alice Uppercase``.
"""

from __future__ import annotations

import json
import xml.etree.ElementTree as ET
from pathlib import Path

import requests

UID = "Alice"
DISPLAY = next(u["display_name"] for u in json.loads(
    (Path(__file__).parent / "fixtures" / "users.json").read_text())["users"]
    if u["uid"] == UID)


def _session(target):
    cred = target["users"][UID]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    s.headers["OCS-APIRequest"] = "true"
    return target["base_url"], s


def test_display_name_in_ocs_principal_and_owner(target):
    base, s = _session(target)
    r = s.get(f"{base}/ocs/v2.php/cloud/user", params={"format": "json"})
    assert r.json()["ocs"]["data"]["display-name"] == DISPLAY

    r = s.request("PROPFIND", f"{base}/remote.php/dav/principals/users/{UID}/",
                  headers={"Depth": "0"},
                  data='<d:propfind xmlns:d="DAV:"><d:prop><d:displayname/></d:prop></d:propfind>')
    assert ET.fromstring(r.content).find(".//{DAV:}displayname").text == DISPLAY

    r = s.request("PROPFIND", f"{base}/remote.php/dav/files/{UID}/", headers={"Depth": "0"},
                  data='<d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">'
                       '<d:prop><oc:owner-display-name/></d:prop></d:propfind>')
    node = ET.fromstring(r.content).find(".//{http://owncloud.org/ns}owner-display-name")
    assert node is not None and node.text == DISPLAY
