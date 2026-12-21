"""``/remote.php/webdav/`` serves the tree in place, as Nextcloud does.

``files.propfind-legacy-webdav`` covers a PROPFIND; this pins the write
path a legacy client uses: PUT, MOVE with a legacy ``Destination``, and
hrefs that stay under ``/remote.php/webdav/``.

Regression it caught: every method answered 301 to
``/remote.php/dav/files/<lowercased user>/``, which PROPFIND/PUT/MOVE
clients do not follow, so clients configured with the legacy URL broke.
"""

from __future__ import annotations

import xml.etree.ElementTree as ET

import pytest
import requests


@pytest.mark.parametrize("uid", ["bob", "Alice"])
def test_legacy_put_move_propfind(target, uid):
    cred = target["users"][uid]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    root = f"{target['base_url']}/remote.php/webdav"
    src, dst = f"{root}/compat-pin-legacy-a.txt", f"{root}/compat-pin-legacy-b.txt"
    try:
        assert s.put(src, data=b"legacy").status_code in (201, 204)
        r = s.request("MOVE", src, headers={"Destination": dst})
        assert r.status_code in (201, 204), r.text
        assert s.get(dst).content == b"legacy"

        r = s.request("PROPFIND", f"{root}/", headers={"Depth": "1"})
        assert r.status_code == 207
        hrefs = [e.text for e in ET.fromstring(r.content).iter("{DAV:}href")]
        assert "/remote.php/webdav/" in hrefs
        assert "/remote.php/webdav/compat-pin-legacy-b.txt" in hrefs
        assert all(h.startswith("/remote.php/webdav/") for h in hrefs), hrefs
    finally:
        s.request("DELETE", src)
        s.request("DELETE", dst)
