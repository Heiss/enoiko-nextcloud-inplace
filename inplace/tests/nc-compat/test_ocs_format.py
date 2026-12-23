"""The OCS API speaks XML to those who do not ask for JSON.

Regression it would catch: JSON for everybody, which a script written for
Nextcloud cannot parse, and an empty answer for an unknown address (decision
``nc-ocs-xml.md``). Runs against the reference too.
"""

from __future__ import annotations

import xml.etree.ElementTree as ET

import pytest
import requests

USER = "cloud/user"


def _get(target, path, accept=None, **params):
    cred = target["users"]["Alice"]
    return requests.get(f"{target['base_url']}/ocs/{path}", params=params,
                        auth=(cred["login"], cred["app_password"]),
                        headers={"OCS-APIRequest": "true", "Accept": accept})


@pytest.mark.parametrize("accept, format, json", [
    (None, "json", True),
    ("application/json", None, True),
    ("text/plain, application/json", None, True),
    (None, None, False),
    ("*/*", None, False),
    ("application/xml, application/json", None, False),
    ("application/json;q=0.9", None, False),
    ("application/json", "xml", False),
    (None, "JSON", False),
])
def test_who_gets_which(target, accept, format, json):
    r = _get(target, f"v2.php/{USER}", accept, **({"format": format} if format else {}))
    assert r.status_code == 200
    kind = "json" if json else "xml"
    assert r.headers["Content-Type"] == f"application/{kind}; charset=utf-8"
    data = r.json()["ocs"]["data"] if json else ET.fromstring(r.content).find("data")
    assert (data["id"] if json else data.findtext("id")) == "Alice"


def test_values(target):
    root = ET.fromstring(_get(target, "v1.php/cloud/capabilities").content)
    assert [e.tag for e in root.find("meta")] == [
        "status", "statuscode", "message", "totalitems", "itemsperpage"]
    files = root.find("data/capabilities/files")
    assert files.findtext("bigfilechunking") == "1"
    assert {e.tag for e in root.find("data/capabilities/activity/apiv2")} == {"element"}
    root = ET.fromstring(_get(target, "v2.php/cloud/capabilities").content)
    assert len(root.find("meta")) == 3


@pytest.mark.parametrize("version, status", [("v1", 200), ("v2", 404)])
def test_an_address_nobody_serves(target, version, status):
    r = _get(target, f"{version}.php/apps/nothing/here")
    assert r.status_code == status
    root = ET.fromstring(r.content)
    assert root.findtext("meta/statuscode") == "998" and len(root.find("data")) == 0
    r = _get(target, f"{version}.php/apps/nothing/here", format="json")
    assert (r.status_code, r.json()["ocs"]["meta"]["statuscode"]) == (status, 998)
