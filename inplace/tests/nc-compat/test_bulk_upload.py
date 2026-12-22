"""Many small files in one request, as Nextcloud's dav.bulkupload 1.0.

The desktop client batches small files into ``POST /remote.php/dav/bulk``
when the ``dav.bulkupload`` capability says so. Regression it would
catch: no capability and no endpoint, so every small file cost its own
request (decision ``nc-bulk-upload.md``); or a wrong hash being written
anyway. Runs against the reference too.
"""

from __future__ import annotations

import hashlib
import json
import uuid

import requests

BOUNDARY = "boundary_compat"


def _auth(target, uid):
    cred = target["users"][uid]
    return (cred["login"], cred["app_password"])


def _body(parts):
    out = b""
    for path, data, headers in parts:
        h = {
            "X-File-Path": path,
            "X-File-MD5": hashlib.md5(data).hexdigest(),
            "X-File-Mtime": "1700000000",
            "Content-Length": str(len(data)),
        }
        h.update(headers)
        out += f"--{BOUNDARY}\r\n".encode()
        out += "".join(f"{k}: {v}\r\n" for k, v in h.items() if v is not None).encode()
        out += b"\r\n" + data + b"\r\n"
    return out + f"--{BOUNDARY}--\r\n".encode()


def _post(target, auth, parts):
    return requests.post(
        f"{target['base_url']}/remote.php/dav/bulk",
        data=_body(parts),
        auth=auth,
        headers={"Content-Type": f'multipart/related; boundary="{BOUNDARY}"'},
    )


def test_bulk_upload(target):
    base = target["base_url"]
    auth = _auth(target, "Alice")
    login = target["users"]["Alice"]["login"]
    caps = requests.get(
        f"{base}/ocs/v2.php/cloud/capabilities",
        auth=auth,
        headers={"OCS-APIRequest": "true"},
        params={"format": "json"},
    ).json()["ocs"]["data"]["capabilities"]
    assert caps["dav"]["bulkupload"] == "1.0"

    tag = uuid.uuid4().hex[:8]
    a, b, c = f"/bulk-{tag}-a.txt", f"/bulk-{tag}-b.txt", f"/bulk-{tag}-missing/c.txt"
    dav = lambda p: f"{base}/remote.php/dav/files/{login}{p}"  # noqa: E731
    try:
        sha1 = "SHA1:" + hashlib.sha1(b"second").hexdigest()
        r = _post(
            target,
            auth,
            [
                (a, b"first", {}),
                (b, b"second", {"X-File-MD5": None, "OC-Checksum": sha1}),
                (c, b"third", {}),
            ],
        )
        assert r.status_code == 200, r.text
        d = json.loads(r.text)
        assert set(d) == {a, b, c}
        for p in (a, b):
            assert d[p]["error"] is False
            assert set(d[p]) == {"error", "etag", "fileid", "permissions"}
            assert "W" in d[p]["permissions"] and d[p]["etag"] and d[p]["fileid"]
        # No folder is made for a file: that file fails, the others land.
        assert d[c]["error"] is True and d[c]["message"]
        assert requests.get(dav(a), auth=auth).content == b"first"
        assert requests.get(dav(b), auth=auth).content == b"second"
        r = requests.request(
            "PROPFIND",
            dav(a),
            auth=auth,
            headers={"Depth": "0"},
            data='<?xml version="1.0"?><d:propfind xmlns:d="DAV:"><d:prop><d:getlastmodified/></d:prop></d:propfind>',
        )
        assert "14 Nov 2023 22:13:20" in r.text

        # A part whose hash is wrong stops the request: what came before it
        # is written and reported, it and what follows are not.
        r = _post(target, auth, [(a, b"again", {}), (b, b"corrupt", {"X-File-MD5": "0" * 32}), (c, b"x", {})])
        assert r.status_code == 400
        d = json.loads(r.text)
        assert list(d) == [a] and d[a]["error"] is False
        assert requests.get(dav(b), auth=auth).content == b"second"
    finally:
        for p in (a, b):
            requests.delete(dav(p), auth=auth)


def test_not_multipart_related(target):
    r = requests.post(
        f"{target['base_url']}/remote.php/dav/bulk",
        data=b"x",
        auth=_auth(target, "Alice"),
        headers={"Content-Type": "multipart/form-data; boundary=x"},
    )
    assert r.status_code == 400
