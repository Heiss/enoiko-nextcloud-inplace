"""Photos by town: ``/remote.php/dav/photos/<uid>/places/``.

The answers are the Nextcloud 35.0.4 reference's. Nextcloud takes the names
from a table it downloads, so on a reference without internet access the
tests are skipped.
"""

from __future__ import annotations

import os
import struct
import subprocess
import time
import uuid

import pytest

from test_photo_albums import NS, _list, _patch, _session

GPS = (f"<d:propfind {NS}><d:prop><nc:metadata-photos-gps/><nc:metadata-photos-place/>"
       "</d:prop></d:propfind>")
# A grey square of 8 by 8 pixels.
JPEG = bytes.fromhex(
    "ffd8ffe000104a46494600010100000100010000ffdb0043001b12141714111b1716171e1c1b2028422b"
    "28252528513a3d3042605565645f555d5b6a7899816a7190735b5d85b586909ea3abadab6780bcc9baa6"
    "c799a8aba4ffdb0043011c1e1e2823284e2b2b4ea46e5d6ea4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4"
    "a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4ffc00011080008000803"
    "012200021101031101ffc4001500010100000000000000000000000000000004ffc40014100100000000"
    "000000000000000000000000ffc40014010100000000000000000000000000000000ffc4001411010000"
    "0000000000000000000000000000ffda000c03010002110311003f0090007fffd9")
MUENSTER, NEARBY, BOCHOLT = (51.9607, 7.6261), (51.961, 7.625), (51.8386, 6.615)


def _photo(position, stem):
    """A photo taken there. ``stem`` makes its content one of a kind."""
    lat, lon = position

    def degrees(v):
        s = round(v * 3600 * 10_000)
        return struct.pack(">6I", s // 36_000_000, 1, s // 600_000 % 60, 1, s % 600_000, 10_000)

    # One directory that points to the GPS directory, then its two values.
    gps = 8 + 2 + 12 + 4
    data = gps + 2 + 4 * 12 + 4
    entry = lambda tag, kind, n, value: struct.pack(">HHI", tag, kind, n) + value  # noqa: E731
    at = lambda offset: struct.pack(">I", offset)  # noqa: E731
    tiff = (b"MM\0*" + at(8)
            + struct.pack(">H", 1) + entry(0x8825, 4, 1, at(gps)) + at(0)
            + struct.pack(">H", 4)
            + entry(1, 2, 2, b"N\0\0\0") + entry(2, 5, 3, at(data))
            + entry(3, 2, 2, b"E\0\0\0") + entry(4, 5, 3, at(data + 24)) + at(0)
            + degrees(lat) + degrees(lon))
    exif = b"Exif\0\0" + tiff
    note = stem.encode()
    return (JPEG[:2] + b"\xff\xe1" + struct.pack(">H", len(exif) + 2) + exif
            + b"\xff\xfe" + struct.pack(">H", len(note) + 2) + note + JPEG[2:])


def _upload(target, s, files, name, position):
    r = s.put(f"{files}/{name}", data=_photo(position, name),
              headers={"Content-Type": "image/jpeg"})
    assert r.status_code == 201
    if target.get("target") != "enoiko":
        # Nextcloud looks the town up in a background job.
        fid = _list(s, f"{files}/{name}", "0")[0][1]["fileid"]
        subprocess.run(["docker", "exec", "-u", "www-data",
                        os.environ.get("NC_REF_CONTAINER", "nc-compat-ref"), "php", "occ",
                        "metadata:get", fid, s.auth[0], "--refresh"], capture_output=True)


def _names(s, url):
    # The reference lists what is in the trash too, without a name.
    return {p.get("file-name") for _, p, _ in _list(s, url)[1:]}


def _wait_for(target, s, url, *names):
    """Positions are read after the upload was answered."""
    until = time.monotonic() + 30
    while True:
        there = s.request("PROPFIND", url, headers={"Depth": "0"}).status_code == 207
        if there and set(names) <= _names(s, url):
            return
        if time.monotonic() > until or target.get("target") != "enoiko":
            break
        time.sleep(0.5)
    if target.get("target") != "enoiko":
        pytest.skip("the reference has no table of towns")
    pytest.fail(f"{url} does not show {names}")


def test_photos_are_found_by_the_town_they_were_taken_in(target):
    """``places/`` was always empty."""
    s, files, photos = _session(target, "Alice")
    stem = f"pl-{uuid.uuid4().hex[:8]}"
    places = f"{photos}/places"
    one, two, other = (f"{stem}-{n}.jpg" for n in ("a", "b", "c"))
    muenster, bocholt = f"{places}/M%C3%BCnster", f"{places}/Bocholt"
    try:
        for name, position in ((one, MUENSTER), (two, NEARBY), (other, BOCHOLT)):
            _upload(target, s, files, name, position)
        _wait_for(target, s, muenster, one, two)
        _wait_for(target, s, bocholt, other)

        entries = _list(s, places + "/")
        assert entries[0][1]["nbItems"] == str(len(entries) - 1)
        towns = {h.lower().rstrip("/").rsplit("/", 1)[1]: (p, f) for h, p, f in entries[1:]}
        props, found = towns["m%c3%bcnster"]
        shown = _list(s, muenster)[1:]
        assert "<d:collection/>" in found
        assert props["nbItems"] == str(len(shown))
        assert props["last-photo"] == shown[0][1]["fileid"]
        assert "location" not in props
        home = {h.rstrip("/").rsplit("/", 1)[1]: p for h, p, _ in _list(s, photos + "/")[1:]}
        assert home["places"]["nbItems"] == entries[0][1]["nbItems"]

        [(href, props, _)] = [e for e in shown if e[1].get("file-name") == one]
        assert href.endswith(f"/{props['fileid']}-{one}")
        assert props["permissions"] == "GDNVW"
        photo = target["base_url"] + href
        r = s.request("PROPFIND", photo, data=GPS, headers={"Depth": "0"})
        assert "<nc:metadata-photos-place>Münster</nc:metadata-photos-place>" in r.text
        assert "<latitude>51.9607</latitude><longitude>7.6261</longitude>" in r.text
        assert s.get(photo).content == _photo(MUENSTER, one)
        assert " 200 " in _patch(s, photo, "<oc:favorite>1</oc:favorite>").text
        if target.get("target") == "enoiko":  # The reference says 200 and drops it.
            assert _list(s, f"{files}/{one}", "0")[0][1]["favorite"] == "1"

        # A place only shows. The file is safe from everything done here.
        assert s.delete(photo).status_code == 403
        assert s.delete(muenster).status_code == 403
        assert s.request("MKCOL", f"{places}/{stem}").status_code == 403
        assert s.request("MOVE", muenster, headers={
            "Destination": f"{places}/{stem}"}).status_code == 403
        assert s.request("COPY", f"{files}/{one}", headers={
            "Destination": f"{bocholt}/{one}"}).status_code == 403
        assert s.get(f"{files}/{one}").status_code == 200
        assert s.get(photo.replace("/M%C3%BCnster/", "/Bocholt/")
                     .replace("/M%c3%bcnster/", "/Bocholt/")).status_code == 404
        assert s.request("PROPFIND", f"{places}/{stem}").status_code == 404

        # Nobody else finds them there.
        bob, _, theirs = _session(target, "bob")
        r = bob.request("PROPFIND", f"{theirs}/places/M%C3%BCnster", headers={"Depth": "1"})
        assert one not in r.text
    finally:
        for name in (one, two, other):
            s.delete(f"{files}/{name}")


def test_a_deleted_photo_leaves_its_place(target):
    if target.get("target") != "enoiko":
        pytest.skip("the reference still lists photos that are in the trash")
    s, files, photos = _session(target, "Alice")
    name = f"pl-{uuid.uuid4().hex[:8]}.jpg"
    # Nobody else in the suite goes there.
    town = f"{photos}/places/Longyearbyen"
    _upload(target, s, files, name, (78.5, 14.0))
    _wait_for(target, s, town, name)
    assert s.delete(f"{files}/{name}").status_code == 204
    assert s.request("PROPFIND", town, headers={"Depth": "0"}).status_code == 404
