"""``OC-Checksum`` is kept with an upload and given back.

Regression it would catch: the header thrown away, so that the desktop
client can no longer tell a damaged download (decision
``nc-checksums.md``). Runs against the reference too.
"""

from __future__ import annotations

import uuid
import xml.etree.ElementTree as ET

import pytest
import requests

OC = "{http://owncloud.org/ns}"
BODY = ('<d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">'
        "<d:prop><oc:checksums/></d:prop></d:propfind>")
MD5 = "MD5:900150983cd24fb0d6963f7d28e17f72"


@pytest.fixture
def dav(target):
    cred = target["users"]["Alice"]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    root = f"{target['base_url']}/remote.php/dav"
    made = []

    def call(method, path, to=None, **kw):
        s.cookies.clear()
        if to:
            kw.setdefault("headers", {})["Destination"] = f"{root}/{to}"
        if method in ("PUT", "MOVE", "COPY"):
            made.append(to or path)
        return s.request(method, f"{root}/{path}", **kw)

    yield call
    for path in made:
        if path.startswith("files/"):
            s.delete(f"{root}/{path}")


def _name():
    return f"files/Alice/{uuid.uuid4().hex}.txt"


def _checksums(dav, path):
    r = dav("PROPFIND", path, data=BODY, headers={"Depth": "0"})
    assert r.status_code == 207
    return [e.text for e in ET.fromstring(r.content).iter(f"{OC}checksum")]


def test_an_upload_keeps_its_checksum(dav):
    f = _name()
    dav("PUT", f, data=b"abc", headers={"OC-Checksum": f"{MD5} SHA1:a9"})
    assert _checksums(dav, f) == [MD5, "SHA1:a9"]
    assert dav("GET", f).headers["OC-Checksum"] == f"{MD5} SHA1:a9"


def test_none_was_sent(dav):
    f = _name()
    dav("PUT", f, data=b"abc")
    assert _checksums(dav, f) == []
    assert "OC-Checksum" not in dav("GET", f).headers


@pytest.mark.parametrize("body", [b"other", b"abc"])
def test_it_ends_with_the_next_upload(dav, body):
    """Even one of the same bytes: it was not said for that one."""
    f = _name()
    dav("PUT", f, data=b"abc", headers={"OC-Checksum": MD5})
    dav("PUT", f, data=body)
    assert _checksums(dav, f) == []
    assert "OC-Checksum" not in dav("GET", f).headers


def test_it_moves_along(dav):
    f, to = _name(), _name()
    dav("PUT", f, data=b"abc", headers={"OC-Checksum": MD5})
    assert dav("MOVE", f, to=to).status_code == 201
    assert _checksums(dav, to) == [MD5]


def test_an_upload_in_parts(dav):
    f, up = _name(), f"uploads/Alice/{uuid.uuid4().hex}"
    dav("MKCOL", up, to=f)
    dav("PUT", f"{up}/1", data=b"abc", headers={})
    r = dav("MOVE", f"{up}/.file", to=f, headers={"OC-Checksum": MD5, "OC-Total-Length": "3"})
    assert r.status_code == 201
    assert _checksums(dav, f) == [MD5]
