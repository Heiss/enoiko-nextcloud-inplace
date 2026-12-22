"""MKCOL refuses what Nextcloud refuses.

Regression it caught: upstream's Nextcloud MKCOL probed only for an
existing FOLDER, so MKCOL on a file's URL answered 201 and created a
folder of the same name beside the file: two resources under one URL
(litmus ``basic``: ``mkcol_over_plain``). It also ignored a request body
that Nextcloud refuses with 415 (``mkcol_with_body``). Pinned here as
well as in litmus because litmus is not installed everywhere the suite
runs.
"""

from __future__ import annotations

import requests

UID = "Alice"


def test_mkcol_refusals(target):
    cred = target["users"][UID]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    root = f"{target['base_url']}/remote.php/dav/files/{cred['login']}/pin-mkcol"
    s.request("DELETE", root)
    try:
        assert s.request("MKCOL", root).status_code == 201
        assert s.request("MKCOL", root).status_code == 405
        assert s.put(f"{root}/plain", data=b"x").status_code in (201, 204)

        assert s.request("MKCOL", f"{root}/plain").status_code == 405
        assert s.request("MKCOL", f"{root}/plain/").status_code == 405
        listing = s.request("PROPFIND", root, headers={"Depth": "1"}).text
        assert "pin-mkcol/plain/</d:href>" not in listing, "a folder was created over the file"

        r = s.request("MKCOL", f"{root}/body", data=b"afafafaf",
                      headers={"Content-Type": "xzy-foo/bar-512"})
        assert r.status_code == 415
        assert s.request("MKCOL", f"{root}/missing/child").status_code == 409
    finally:
        s.request("DELETE", root)
