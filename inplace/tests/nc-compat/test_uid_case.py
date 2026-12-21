"""Roadmap item 1: a mixed-case uid survives the round trip.

The differential runs in ``test_diff.py`` cover this too, but as whole
scenarios, and those stay xfail until every other property matches. This
pins the one invariant on its own, so it cannot regress behind an unrelated
gap: a client configured as ``Alice`` gets ``Alice`` back from OCS
``cloud/user`` (it builds every DAV path from that ``id``) and in every
href, never Enoiko's canonical lowercase ``alice``.

Regression it caught: Enoiko lowercased the Basic-auth username and echoed
that, so desktop and Android clients of a mixed-case Nextcloud account
compared ``/remote.php/dav/files/alice/`` against their stored ``Alice``.

Holds against the reference too, so it is a statement about Nextcloud, not
about Enoiko.
"""

from __future__ import annotations

import xml.etree.ElementTree as ET

import pytest
import requests

UID = "Alice"


@pytest.fixture
def alice(target):
    cred = target["users"][UID]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    s.headers["OCS-APIRequest"] = "true"
    return target["base_url"], s


def test_ocs_user_id_keeps_case(alice):
    base, s = alice
    r = s.get(f"{base}/ocs/v2.php/cloud/user", params={"format": "json"})
    assert r.status_code == 200
    assert r.json()["ocs"]["data"]["id"] == UID


def test_propfind_hrefs_keep_case(alice):
    base, s = alice
    r = s.request("PROPFIND", f"{base}/remote.php/dav/files/{UID}/", headers={"Depth": "1"})
    assert r.status_code == 207
    hrefs = [e.text for e in ET.fromstring(r.content).iter("{DAV:}href")]
    assert hrefs
    for href in hrefs:
        assert href.startswith(f"/remote.php/dav/files/{UID}/"), href
