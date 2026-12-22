"""LOCK and UNLOCK on Nextcloud's file paths, and every write honouring them.

Regression it caught: upstream's Nextcloud surface had no LOCK arm (405)
and advertised ``DAV: 1, 3``, so litmus ``locks`` never ran, while DELETE,
MOVE, PROPPATCH and MKCOL ignored a lock taken through native WebDAV on
the same file. Nextcloud 35 is class 2. Pinned here as well as in litmus
because litmus is not installed everywhere the suite runs.
"""

from __future__ import annotations

import requests

UID = "Alice"
LOCKINFO = ('<?xml version="1.0"?><D:lockinfo xmlns:D="DAV:"><D:lockscope><D:exclusive/>'
            "</D:lockscope><D:locktype><D:write/></D:locktype><D:owner>pin</D:owner></D:lockinfo>")


def _lock(s, url, depth="0"):
    r = s.request("LOCK", url, data=LOCKINFO, headers={"Depth": depth, "Timeout": "Second-600"})
    assert r.status_code in (200, 201), r.text
    return r.headers["Lock-Token"], r.text


def test_locks_guard_every_write(target):
    cred = target["users"][UID]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    root = f"{target['base_url']}/remote.php/dav/files/{cred['login']}/pin-locks"
    s.request("DELETE", root)
    try:
        assert "2" in s.request("OPTIONS", f"{root}/").headers.get("DAV", "")
        assert s.request("MKCOL", root).status_code == 201
        f = f"{root}/f.txt"
        assert s.put(f, data=b"x").status_code in (201, 204)

        token, body = _lock(s, f)
        assert f"/remote.php/dav/files/{cred['login']}/pin-locks/f.txt</D:href></D:lockroot>" in body
        dest = {"Destination": f"{root}/g.txt"}
        prop = ('<D:propertyupdate xmlns:D="DAV:"><D:set><D:prop><x xmlns="urn:pin">1</x>'
                "</D:prop></D:set></D:propertyupdate>")
        assert s.delete(f).status_code == 423
        assert s.request("MOVE", f, headers=dest).status_code == 423
        assert s.request("PROPPATCH", f, data=prop).status_code == 423
        assert s.put(f, data=b"y").status_code == 423
        assert s.put(f, data=b"y", headers={"If": f"({token})"}).status_code in (201, 204)
        assert s.request("UNLOCK", f, headers={"Lock-Token": token}).status_code == 204
        assert s.request("PROPPATCH", f, data=prop).status_code == 207

        token, _ = _lock(s, f"{root}/", depth="infinity")
        assert s.put(f"{root}/new.txt", data=b"z").status_code == 423
        assert s.request("MKCOL", f"{root}/sub").status_code == 423
        assert s.request("MOVE", f, headers=dest).status_code == 423
        assert s.request("MKCOL", f"{root}/sub", headers={"If": f"({token})"}).status_code == 201
        assert s.request("UNLOCK", f"{root}/", headers={"Lock-Token": token}).status_code == 204
    finally:
        s.request("DELETE", root)
