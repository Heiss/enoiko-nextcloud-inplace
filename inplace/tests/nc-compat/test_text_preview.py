"""Text files have previews, and GET carries ``OC-ETag``, as in Nextcloud.

``files.put-propfind`` covers both inside a whole scenario; this pins them
on their own so they cannot regress behind an unrelated gap.

Regressions it caught: ``nc:has-preview`` was ``false`` for ``text/plain``
and ``/index.php/core/preview`` answered 404, so the Android and desktop
file lists showed a generic icon where Nextcloud shows the first lines; and
a file GET had ``ETag`` but no ``OC-ETag``, which the desktop client prefers.
"""

from __future__ import annotations

import os
import xml.etree.ElementTree as ET

import pytest
import requests

PROPS = """<?xml version="1.0"?>
<d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns" xmlns:nc="http://nextcloud.org/ns">
  <d:prop><oc:fileid/><nc:has-preview/></d:prop>
</d:propfind>"""


@pytest.mark.parametrize("uid", ["bob", "Alice"])
def test_text_preview_and_oc_etag(target, uid):
    cred = target["users"][uid]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    base = target["base_url"]
    url = f"{base}/remote.php/dav/files/{uid}/compat-pin-preview.txt"
    assert s.put(url, data="Hallo Grüße\n# Titel\n".encode()).status_code in (201, 204)
    try:
        r = s.request("PROPFIND", url, headers={"Depth": "0"}, data=PROPS)
        assert r.status_code == 207
        tree = ET.fromstring(r.content)
        assert tree.find(".//{http://nextcloud.org/ns}has-preview").text == "true"
        fileid = tree.find(".//{http://owncloud.org/ns}fileid").text

        p = s.get(f"{base}/index.php/core/preview",
                  params={"fileId": fileid, "x": 256, "y": 256})
        assert p.status_code == 200
        assert p.headers["Content-Type"].startswith("image/")
        assert p.content[:2] == b"\xff\xd8" or p.content[:8] == b"\x89PNG\r\n\x1a\n"
        if dump := os.environ.get("NC_COMPAT_PREVIEW_DUMP"):
            with open(f"{dump}-{uid}.img", "wb") as f:
                f.write(p.content)

        g = s.get(url)
        assert g.status_code == 200
        assert g.headers.get("OC-ETag"), g.headers
    finally:
        s.request("DELETE", url)
