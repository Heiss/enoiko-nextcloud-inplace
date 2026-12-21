"""Two file-surface regressions, pinned on their own.

``files.move-copy`` stays xfail until every file property matches, so its
statuses could regress behind that gap unseen. This pins them directly:

* COPY on ``/remote.php/dav/files/<uid>/`` answers 201, then 412 for
  ``Overwrite: F`` onto the existing target. Regression it caught: the
  Nextcloud handler had no COPY arm and answered 405, so "copy" in the
  desktop and Android clients failed.
* The favourites ``REPORT`` (``oc:filter-files``) is well-formed XML.
  Regression it caught: the body used the ``ocs:`` prefix without declaring
  it, and Android's favourites view could not parse it.

Holds against the reference too, so it is a statement about Nextcloud.
"""

from __future__ import annotations

import xml.etree.ElementTree as ET

import pytest
import requests

UIDS = ["bob", "Alice"]

FAVORITES = """<?xml version="1.0"?>
<oc:filter-files xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">
  <d:prop><oc:fileid/><oc:favorite/><oc:share-types/></d:prop>
  <oc:filter-rules><oc:favorite>1</oc:favorite></oc:filter-rules>
</oc:filter-files>"""


def _session(target, uid):
    cred = target["users"][uid]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    return target["base_url"], s


@pytest.mark.parametrize("uid", UIDS)
def test_copy_and_overwrite_false(target, uid):
    base, s = _session(target, uid)
    root = f"{base}/remote.php/dav/files/{uid}/compat-pin-copy"
    s.request("DELETE", root)
    try:
        assert s.request("MKCOL", root).status_code == 201
        assert s.put(f"{root}/a.txt", data=b"pin").status_code in (201, 204)
        dest = f"{root}/b.txt"
        r = s.request("COPY", f"{root}/a.txt", headers={"Destination": dest})
        assert r.status_code == 201, r.text
        assert s.get(dest).content == b"pin"
        r = s.request(
            "COPY", f"{root}/a.txt", headers={"Destination": dest, "Overwrite": "F"}
        )
        assert r.status_code == 412, r.text
    finally:
        s.request("DELETE", root)


@pytest.mark.parametrize("uid", UIDS)
def test_favorites_report_is_well_formed(target, uid):
    base, s = _session(target, uid)
    r = s.request(
        "REPORT",
        f"{base}/remote.php/dav/files/{uid}/",
        data=FAVORITES,
        headers={"Content-Type": "application/xml"},
    )
    assert r.status_code == 207
    ET.fromstring(r.content)  # raises on an undeclared prefix
