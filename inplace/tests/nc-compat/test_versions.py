"""File versions round trip, and every blob reference still accounted for.

Gap it closed: upstream keeps no history, so an overwrite dropped the old
content and ``/remote.php/dav/versions/`` did not exist (scenario
``files.versions``). Pinned here: list, read, label, restore (the
current content becomes a version itself), delete, and that a stranger
sees none of it. The last check recomputes every manifest's reference
count the way upstream's ``manifests_consistency`` job does, with the
versions table counted: a version that held no reference would let the
garbage collector delete its content, and one counted twice would leak.
"""

from __future__ import annotations

import os
import shlex
import subprocess

import pytest
import requests

UID = "Alice"
OTHER = "bob"

LIST = """<?xml version="1.0"?>
<d:propfind xmlns:d="DAV:" xmlns:nc="http://nextcloud.org/ns">
 <d:prop><d:getcontentlength/><nc:version-label/></d:prop>
</d:propfind>"""


def _session(target, uid):
    cred = target["users"][uid]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    return s, cred["login"]


def _versions(s, url):
    r = s.request("PROPFIND", url, data=LIST, headers={"Depth": "1"})
    assert r.status_code == 207, r.text
    hrefs = [h.split("</d:href>")[0] for h in r.text.split("<d:href>")[1:]]
    return [h.rstrip("/").rsplit("/", 1)[1] for h in hrefs if not h.endswith("/")]


def test_versions_round_trip(target):
    s, login = _session(target, UID)
    base = target["base_url"]
    folder = f"{base}/remote.php/dav/files/{login}/pin-versions"
    s.request("DELETE", folder)
    try:
        assert s.request("MKCOL", folder).status_code == 201
        r = s.put(f"{folder}/v.txt", data=b"one", headers={"X-OC-Mtime": "1767225600"})
        assert r.status_code in (201, 204)
        nc_id = int(r.headers["OC-FileId"][:8])
        assert s.put(f"{folder}/v.txt", data=b"two!",
                     headers={"X-OC-Mtime": "1767312000"}).status_code in (201, 204)

        vurl = f"{base}/remote.php/dav/versions/{login}/versions/{nc_id}"
        assert _versions(s, vurl) == ["1767225600"]
        v1 = f"{vurl}/1767225600"
        assert s.get(v1).content == b"one"

        label = ('<d:propertyupdate xmlns:d="DAV:" xmlns:nc="http://nextcloud.org/ns">'
                 "<d:set><d:prop><nc:version-label>first</nc:version-label></d:prop></d:set>"
                 "</d:propertyupdate>")
        assert s.request("PROPPATCH", v1, data=label).status_code == 207
        assert "<nc:version-label>first</nc:version-label>" in s.request(
            "PROPFIND", vurl, data=LIST, headers={"Depth": "1"}).text

        stranger, _ = _session(target, OTHER)
        assert stranger.request("PROPFIND", vurl.replace(f"/{login}/", "/bob/"),
                                headers={"Depth": "1"}).status_code == 404
        assert stranger.get(v1).status_code in (401, 403, 404)

        restore = {"Destination": f"{base}/remote.php/dav/versions/{login}/restore/target"}
        assert s.request("MOVE", v1, headers=restore).status_code == 204
        assert s.get(f"{folder}/v.txt").content == b"one"
        names = _versions(s, vurl)
        assert sorted(names) == ["1767225600", "1767312000"], names
        assert s.get(f"{vurl}/1767312000").content == b"two!"

        assert s.request("DELETE", f"{vurl}/1767312000").status_code == 204
        assert _versions(s, vurl) == ["1767225600"]
    finally:
        s.request("DELETE", folder)
    _assert_references_balanced()


def _assert_references_balanced():
    cmd = os.environ.get("NC_COMPAT_PSQL")
    if not cmd:
        pytest.skip("reference check needs NC_COMPAT_PSQL (set by run.sh)")
    sql = """SELECT count(*) FROM storage.chunk_manifests m
              WHERE m.ref_count <>
                    (SELECT count(*) FROM storage.files f WHERE f.blob_hash = m.file_hash)
                  + (SELECT count(*) FROM storage.content_derived_blobs d WHERE d.blob_hash = m.file_hash)
                  + (SELECT count(*) FROM storage.file_attached_blobs a WHERE a.blob_hash = m.file_hash)
                  + (SELECT count(*) FROM inplace.nc_file_versions v WHERE v.blob_hash = m.file_hash)"""
    r = subprocess.run([*shlex.split(cmd), "-qtA", "-c", sql], capture_output=True, text=True)
    assert r.returncode == 0, r.stderr
    assert r.stdout.strip() == "0", "manifest reference counts drifted from their referrers"
