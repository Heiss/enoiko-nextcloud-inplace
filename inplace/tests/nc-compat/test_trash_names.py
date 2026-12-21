"""Trash items are named ``<name>.d<deletion time>`` and can be acted on by it.

``files.trashbin`` compares the listing; this pins the follow-up requests a
client sends with the href it got there: restore (MOVE) and permanent
delete. Regression it caught: items were listed as ``trash/<uuid>`` with
size 0, so clients showed UUIDs instead of the file names Nextcloud gives.
"""

from __future__ import annotations

import re
import xml.etree.ElementTree as ET

import pytest
import requests

PROPS = """<?xml version="1.0"?>
<d:propfind xmlns:d="DAV:" xmlns:nc="http://nextcloud.org/ns">
 <d:prop><nc:trashbin-filename/><d:getcontentlength/></d:prop>
</d:propfind>"""


def _trash(s, base, uid, name):
    r = s.request("PROPFIND", f"{base}/remote.php/dav/trashbin/{uid}/trash",
                  headers={"Depth": "1"}, data=PROPS)
    assert r.status_code == 207
    for resp in ET.fromstring(r.content).iter("{DAV:}response"):
        fn = resp.find(".//{http://nextcloud.org/ns}trashbin-filename")
        if fn is not None and fn.text == name:
            return resp.find("{DAV:}href").text, resp.find(".//{DAV:}getcontentlength").text
    return None, None


@pytest.mark.parametrize("uid", ["bob", "Alice"])
def test_trash_item_named_like_nextcloud(target, uid):
    cred = target["users"][uid]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    base = target["base_url"]
    files = f"{base}/remote.php/dav/files/{uid}"
    name = "compat-pin-trash.txt"
    s.request("DELETE", f"{files}/{name}")
    s.request("DELETE", f"{base}/remote.php/dav/trashbin/{uid}/trash")

    assert s.put(f"{files}/{name}", data=b"bye").status_code in (201, 204)
    assert s.request("DELETE", f"{files}/{name}").status_code == 204
    href, size = _trash(s, base, uid, name)
    assert href and re.fullmatch(rf"/remote\.php/dav/trashbin/{uid}/trash/{re.escape(name)}\.d\d+", href), href
    assert size == "3"

    r = s.request("MOVE", f"{base}{href}",
                  headers={"Destination": f"{base}/remote.php/dav/trashbin/{uid}/restore/{name}"})
    assert r.status_code == 201, r.text
    assert s.get(f"{files}/{name}").content == b"bye"

    assert s.request("DELETE", f"{files}/{name}").status_code == 204
    href, _ = _trash(s, base, uid, name)
    assert s.request("DELETE", f"{base}{href}").status_code == 204
    assert _trash(s, base, uid, name) == (None, None)
