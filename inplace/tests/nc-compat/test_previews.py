"""Previews in the sizes and types, and at the addresses, Nextcloud has them.

Would catch: every preview was a JPEG of 150, 400 or at most 800 pixels, so
a photo opened on a phone was blurred and a transparent picture black; BMP,
OpenDocument and Krita files had none though Nextcloud has; a broken picture
answered 500; and the previews of versions, of the trash, of public links
and by path were 404. Every number below is an answer of the 35.0.4
reference (decision ``nc-previews.md``).
"""

from __future__ import annotations

import io
import re
import struct
import uuid
import zipfile
import zlib

import pytest
import requests

from test_photo_albums import _session
from test_photo_places import JPEG

NS = 'xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns" xmlns:nc="http://nextcloud.org/ns"'
RED, GREEN, CLEAR = (255, 0, 0, 255), (0, 255, 0, 255), (0, 0, 0, 0)


def _png(width, height, colour):
    """A PNG; ``colour(x, y)`` as red, green, blue, alpha."""
    chunk = lambda kind, d: (struct.pack(">I", len(d)) + kind + d  # noqa: E731
                             + struct.pack(">I", zlib.crc32(kind + d)))
    rows = b"".join(b"\0" + b"".join(bytes(colour(x, y)) for x in range(width))
                    for y in range(height))
    return (b"\x89PNG\r\n\x1a\n"
            + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))


def _bmp(width, height):
    row = b"\0\0\xff" * width + b"\0" * (-width * 3 % 4)
    return (b"BM" + struct.pack("<IHHI", 54 + len(row) * height, 0, 0, 54)
            + struct.pack("<IiiHHIIiiII", 40, width, height, 1, 24, 0, 0, 0, 0, 0, 0)
            + row * height)


def _zip(**entries):
    out = io.BytesIO()
    with zipfile.ZipFile(out, "w") as z:
        for name, data in entries.items():
            z.writestr(name.replace("__", "/").replace("_png", ".png"), data)
    return out.getvalue()


def _unfilter(data):
    """Width, height and the pixels of a PNG with 8 bits a colour."""
    at, idat, plte, trns = 8, b"", None, b""
    while at < len(data):
        n, kind = struct.unpack(">I4s", data[at:at + 8])
        body = data[at + 8:at + 8 + n]
        if kind == b"IHDR":
            w, h, depth, colours = struct.unpack(">IIBB", body[:10])
        elif kind == b"IDAT":
            idat += body
        elif kind == b"PLTE":
            plte = body
        elif kind == b"tRNS":
            trns = body
        at += n + 12
    assert depth == 8
    bpp = {0: 1, 2: 3, 3: 1, 4: 2, 6: 4}[colours]
    raw, rows, prev = zlib.decompress(idat), [], bytearray(w * bpp)
    for y in range(h):
        f, line = raw[y * (w * bpp + 1)], bytearray(raw[y * (w * bpp + 1) + 1:][:w * bpp])
        for i in range(len(line)):
            a = line[i - bpp] if i >= bpp else 0
            b, c = prev[i], prev[i - bpp] if i >= bpp else 0
            p = a + b - c
            paeth = min((abs(p - a), 0, a), (abs(p - b), 1, b), (abs(p - c), 2, c))[2]
            line[i] = (line[i] + [0, a, b, (a + b) // 2, paeth][f]) & 255
        rows.append(prev := line)

    def pixel(x, y):
        v = rows[y][x * bpp:(x + 1) * bpp]
        if colours == 3:
            i = v[0]
            return (*plte[i * 3:i * 3 + 3], trns[i] if i < len(trns) else 255)
        return tuple(v) if colours == 6 else (*v, 255)
    return w, h, pixel


def _size(r):
    """Type and size of the picture in an answer."""
    assert r.status_code == 200, (r.status_code, r.url)
    b = r.content
    if b[:4] == b"\x89PNG":
        kind, size = "png", struct.unpack(">II", b[16:24])
    elif b[:4] == b"GIF8":
        kind, size = "gif", struct.unpack("<HH", b[6:10])
    else:
        assert b[:2] == b"\xff\xd8", b[:16]
        at = 2
        while b[at + 1] not in (0xC0, 0xC1, 0xC2):
            at += 2 + struct.unpack(">H", b[at + 2:at + 4])[0]
        h, w = struct.unpack(">HH", b[at + 5:at + 9])
        kind, size = "jpeg", (w, h)
    assert r.headers["Content-Type"] == f"image/{kind}"
    return kind, *size


@pytest.fixture
def folder(target):
    s, files, _ = _session(target, "Alice")
    name = f"previews-{uuid.uuid4().hex[:8]}"
    assert s.request("MKCOL", f"{files}/{name}").status_code == 201
    yield s, target["base_url"], f"{files}/{name}", name
    s.delete(f"{files}/{name}")


def _put(s, url, data):
    r = s.put(url, data=data, headers={"X-OC-MTime": "1600000000"})
    assert r.status_code == 201
    r = s.request("PROPFIND", url, headers={"Depth": "0"}, data=(
        f"<d:propfind {NS}><d:prop><oc:fileid/><nc:has-preview/></d:prop></d:propfind>"))
    return (re.search(r"fileid>(\d+)", r.text)[1],
            re.search(r"has-preview>(\w+)", r.text)[1] == "true")


def test_sizes(folder):
    s, base, url, _ = folder
    # Red above, green in the middle, and nothing below.
    picture = _png(300, 900, lambda x, y: (RED, GREEN, CLEAR)[y // 300])
    fid, has = _put(s, f"{url}/tall.png", picture)
    assert has

    def ask(**q):
        return s.get(f"{base}/index.php/core/preview", params={"fileId": fid, **q})
    for q, size in [
        ({}, (64, 64)),
        ({"x": 64, "y": 64, "a": 1}, (21, 64)),
        ({"x": 64, "y": 64, "a": "true", "mode": "cover"}, (64, 192)),
        ({"x": 65, "y": 65, "a": 1}, (64, 192)),
        ({"x": 1080, "y": 2280, "a": 1}, (300, 900)),
        ({"x": 1024, "y": 1024}, (300, 300)),
        ({"x": -1, "y": -1}, (300, 900)),
        ({"x": 64}, (64, 32)),
    ]:
        assert _size(ask(**q)) == ("png", *size), q
    assert ask(x=0, y=0).status_code == 400
    assert s.get(f"{base}/index.php/core/preview").status_code == 400
    assert ask(fileId=99999999).status_code == 404

    # A cut is the middle; what shone through still does.
    _, _, pixel = _unfilter(ask(x=64, y=64).content)
    for at in [(32, 4), (32, 32), (32, 60)]:
        r, g, _, _ = pixel(*at)
        assert r < 40 and g > 215, at
    _, _, pixel = _unfilter(ask(x=64, y=64, a=1).content)
    assert pixel(10, 5)[0] > 215 and pixel(10, 60)[3] == 0


def test_types(folder):
    s, base, url, _ = folder
    small = _png(30, 20, lambda x, y: RED)
    text = "application/vnd.oasis.opendocument.text"
    gif = (b"GIF89a\x02\0\x02\0\x80\0\0\xff\0\0\0\0\0,\0\0\0\0\x02\0\x02\0\0\x02\x02\x84Q\0;")
    for name, data, has, kind in [
        ("a.png", small, True, "png"),
        ("a.jpg", JPEG, True, "jpeg"),
        ("a.gif", gif, True, "gif"),
        ("a.bmp", _bmp(30, 20), True, "png"),
        ("a.odt", _zip(mimetype=text, Thumbnails__thumbnail_png=small), True, "png"),
        ("a.kra", _zip(mimetype="application/x-krita", mergedimage_png=small,
                       preview_png=_png(3, 3, lambda x, y: RED)), True, "png"),
        ("a.txt", b"Hello", True, "png"),
        # By the type, whatever is inside.
        ("broken.jpg", b"\xff\xd8no", True, None),
        ("bare.odt", _zip(mimetype=text), True, None),
        ("empty.txt", b"", False, None),
        ("a.pdf", b"%PDF-1.4", False, None),
        ("a.docx", _zip(x="y"), False, None),
    ]:
        fid, says = _put(s, f"{url}/{name}", data)
        assert says == has, name
        r = s.get(f"{base}/index.php/core/preview",
                  params={"fileId": fid, "x": 256, "y": 256, "a": 1})
        if kind is None:
            assert r.status_code == 404, name
            continue
        got = _size(r)
        assert got[0] == kind, name
        if name in ("a.png", "a.bmp", "a.odt", "a.kra"):
            assert got[1:] == (30, 20), name
        if name == "a.txt":
            assert got[1:] == (256, 256)


def test_the_picture_of_a_type(folder):
    s, base, url, _ = folder
    for name, data, icon in [("a.pdf", b"%PDF-1.4", "application-pdf"),
                             ("a.zip", _zip(x="y"), "package-x-generic"),
                             ("a.mp3", b"ID3", "audio"),
                             ("broken.png", b"\x89PNG", "image")]:
        fid, _ = _put(s, f"{url}/{name}", data)
        r = s.get(f"{base}/index.php/core/preview", allow_redirects=False,
                  params={"fileId": fid, "x": 64, "y": 64, "mimeFallback": "true"})
        assert r.status_code == 303
        assert r.headers["Location"].endswith(f"/core/img/filetypes/{icon}.svg")
        svg = requests.get(f"{base}/core/img/filetypes/{icon}.svg")
        assert svg.status_code == 200
        assert svg.headers["Content-Type"].startswith("image/svg+xml")


def test_other_addresses(folder, target):
    s, base, url, name = folder
    old, new = _png(30, 20, lambda x, y: RED), _png(20, 40, lambda x, y: GREEN)
    fid, _ = _put(s, f"{url}/a b.png", old)
    for path in ("/index.php/core/preview.png", "/core/preview.png"):
        r = s.get(base + path, params={"file": f"/{name}/a b.png", "x": 64, "y": 64, "a": 1})
        assert _size(r) == ("png", 30, 20)
    assert s.get(f"{base}/index.php/core/preview.png",
                 params={"file": f"/{name}/no.png"}).status_code == 404
    thumbnail = f"{base}/index.php/apps/files/api/v1/thumbnail"
    assert _size(s.get(f"{thumbnail}/64/64/{name}/a%20b.png")) == ("png", 20, 20)
    assert s.get(f"{thumbnail}/64/64/{name}/no.png").status_code == 404
    assert s.get(f"{thumbnail}/0/0/{name}/a%20b.png").status_code == 400
    assert s.get(f"{thumbnail}/64/64/{name}").status_code == 404

    # The old version, once there is a new one.
    assert s.put(f"{url}/a b.png", data=new).status_code == 204
    r = s.request("PROPFIND", f"{base}/remote.php/dav/versions/Alice/versions/{fid}",
                  headers={"Depth": "1"})
    stamps = sorted(int(v) for v in re.findall(r"/versions/\d+/(\d+)<", r.text))
    versions = f"{base}/index.php/apps/files_versions/preview"
    q = {"file": f"/{name}/a b.png", "x": 64, "y": 64}
    assert _size(s.get(versions, params={**q, "version": stamps[0]})) == ("png", 20, 20)
    assert s.get(versions, params={**q, "version": 5}).status_code == 404
    assert s.get(versions).status_code == 400

    # The trash, and only the trash.
    trash = f"{base}/index.php/apps/files_trashbin/preview"
    assert s.get(trash, params={"fileId": fid}).status_code == 404
    assert s.delete(f"{url}/a b.png").status_code == 204
    assert _size(s.get(trash, params={"fileId": fid, "x": 64, "y": 64, "a": 1})) == ("png", 20, 40)
    assert s.get(trash).status_code == 400
    # Someone else's.
    bob, _, _ = _session(target, "bob")
    assert bob.get(trash, params={"fileId": fid}).status_code == 404


def test_links(folder):
    s, base, url, name = folder
    _put(s, f"{url}/a.png", _png(30, 20, lambda x, y: RED))
    _put(s, f"{url}/a.pdf", b"%PDF-1.4")

    def share(path, **more):
        r = s.post(f"{base}/ocs/v2.php/apps/files_sharing/api/v1/shares",
                   headers={"OCS-APIRequest": "true", "Accept": "application/json"},
                   data={"path": path, "shareType": 3, **more})
        return r.json()["ocs"]["data"]["token"]
    preview = f"{base}/index.php/apps/files_sharing/publicpreview"
    link = share(f"/{name}")
    q = {"x": 64, "y": 64, "a": 1}
    assert _size(requests.get(f"{preview}/{link}", params={**q, "file": "/a.png"})) == (
        "png", 30, 20)
    for file, status in [("/no.png", 404), ("/a.pdf", 404), ("/../a.png", 403), ("", 400)]:
        r = requests.get(f"{preview}/{link}", params={"file": file} if file else {})
        assert r.status_code == status, file
    assert requests.get(f"{base}/index.php/s/{link}/preview").status_code == 400
    one = share(f"/{name}/a.png")
    assert _size(requests.get(f"{base}/index.php/s/{one}/preview")) == ("png", 30, 20)
    assert _size(requests.get(f"{base}/s/{one}/preview")) == ("png", 30, 20)
    locked = share(f"/{name}/a.png", password="Sup3r-secret-X!z")
    assert requests.get(f"{preview}/{locked}").status_code in (401, 404)
    assert requests.get(f"{base}/s/{locked}/preview").status_code != 200
    assert requests.get(f"{preview}/nobody").status_code == 404
