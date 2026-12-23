"""What Nextcloud knows about pictures and videos, whoever made them.

Would catch: ``nc:metadata-photos-size`` came from the EXIF data alone, so
most pictures had no size and an edited one had its old one; videos had no
``original_date_time`` below ``files/``; and a video without a date was from
1904. The answers are the Nextcloud 35.0.4 reference's (decision
``nc-photo-facts.md``).
"""

from __future__ import annotations

import re
import shutil
import struct
import time
import uuid
import zlib
from pathlib import Path

import pytest
import requests

from test_photo_albums import NS, _session
from test_photo_places import JPEG
from test_share_mounts import _token

# Two seconds of a test picture, without a date (zero, which is 1904).
VIDEO = (Path(__file__).parents[3] / "tests/fixtures/container-video.mp4").read_bytes()
FACTS = (f"<d:propfind {NS}><d:prop><oc:fileid/><nc:has-preview/><nc:metadata-photos-size/>"
         "<nc:metadata-photos-original_date_time/></d:prop></d:propfind>")
WHEN = 1_600_000_000


def _jpeg(note, exif=b"", height=8, width=16):
    """The grey square, said to be 16 by 8. ``note`` makes it one of a kind."""
    at = JPEG.index(b"\xff\xc0") + 5
    square = JPEG[:at] + struct.pack(">HH", height, width) + JPEG[at + 4:]
    parts = b"\xff\xfe" + struct.pack(">H", len(note) + 2) + note
    if exif:
        parts = b"\xff\xe1" + struct.pack(">H", len(exif) + 8) + b"Exif\0\0" + exif + parts
    return square[:2] + parts + square[2:]


def _exif(orientation, camera_size=None):
    """EXIF with an orientation, and a part about the shot with its size."""
    entry = lambda tag, kind, v: struct.pack(">HHI", tag, kind, 1) + v  # noqa: E731
    short, long = (lambda v: struct.pack(">HH", v, 0)), (lambda v: struct.pack(">I", v))
    n = 2 if camera_size else 1
    out = b"MM\0*" + long(8) + struct.pack(">H", n) + entry(0x112, 3, short(orientation))
    if not camera_size:
        return out + long(0)
    out += entry(0x8769, 4, long(8 + 2 + n * 12 + 4)) + long(0) + struct.pack(">H", 2)
    return (out + entry(0xA002, 4, long(camera_size[0])) + entry(0xA003, 4, long(camera_size[1]))
            + long(0))


def _png(note):
    chunk = lambda kind, d: (struct.pack(">I", len(d)) + kind + d  # noqa: E731
                             + struct.pack(">I", zlib.crc32(kind + d)))
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", 5, 3, 8, 0, 0, 0, 0))
            + chunk(b"tEXt", b"Comment\0" + note)
            + chunk(b"IDAT", zlib.compress(b"\0\x80\x80\x80\x80\x80" * 3)) + chunk(b"IEND", b""))


@pytest.fixture
def folder(target):
    s, files, photos = _session(target, "Alice")
    url = f"{files}/facts-{uuid.uuid4().hex[:8]}"
    assert s.request("MKCOL", url).status_code == 201
    yield s, url, photos
    s.delete(url)


def _put(s, url, name, data):
    r = s.put(f"{url}/{name}", data=data, headers={"X-OC-MTime": str(WHEN)})
    assert r.status_code == 201


def _facts(s, url):
    """File name → what the 200 part says of it."""
    r = s.request("PROPFIND", url, data=FACTS, headers={"Depth": "1"})
    assert r.status_code == 207
    out = {}
    for body in re.findall(r"<d:response>(.*?)</d:response>", r.text, re.S):
        size = re.search(r"<width>(\d+)</width>\s*<height>(\d+)</height>", body)
        date = re.search(r"original_date_time>(-?\d+)<", body)
        out[re.search(r"([^/<]*)/?</d:href>", body)[1]] = {
            "size": size and (int(size[1]), int(size[2])), "date": date and int(date[1]),
            "id": (re.search(r"fileid>(\d+)<", body) or [None, None])[1],
            "preview": "has-preview>true<" in body}
    return out


def _until(look, done):
    until = time.monotonic() + 30
    while not done(found := look()) and time.monotonic() < until:
        time.sleep(0.5)
    return found


def test_pictures_have_their_own_size_and_videos_a_date(folder):
    s, url, photos = folder
    note = uuid.uuid4().bytes.hex().encode()
    files = {
        "plain.jpg": (_jpeg(note), (16, 8), WHEN),
        "scaled.jpg": (_jpeg(note, _exif(1, (4000, 3000))), (16, 8), WHEN),
        "turned.jpg": (_jpeg(note, _exif(6, (16, 8))), (8, 16), WHEN),
        # Without a part about the shot the orientation does not count.
        "half.jpg": (_jpeg(note, _exif(6)), (16, 8), WHEN),
        "plain.png": (_png(note), (5, 3), WHEN),
        # Read as JPEG because of its name, measured as what it is.
        "png.jpg": (_png(note + b"2"), (5, 3), WHEN),
        "none.jpg": (b"no picture " + note, None, WHEN),
        "a.gif": (b"GIF89a\5\0\3\0\0\0\0;" + note, None, None),
        "a.mp4": (VIDEO, None, WHEN),
        "a.mov": (VIDEO, None, WHEN),
        "a.webm": (b"\x1a\x45\xdf\xa3\x84\x42\x82\x84webm" + note, None, None),
    }
    for name, (data, _, _) in files.items():
        _put(s, url, name, data)
    want = {n: (size, date) for n, (_, size, date) in files.items()}

    def said(facts, *names):
        return {n: (facts[n]["size"], facts[n]["date"]) for n in names if n in facts}

    # Enoiko measures a moment after the upload.
    found = _until(lambda: said(_facts(s, url), *want), lambda f: f == want)
    assert found == want

    album = f"{photos}/albums/{url.rsplit('/', 1)[1]}"
    assert s.request("MKCOL", album).status_code == 201
    try:
        for name in files:
            assert s.request("COPY", f"{url}/{name}",
                             headers={"Destination": f"{album}/{name}"}).status_code == 201
        facts = {n.split("-", 1)[-1]: f for n, f in _facts(s, album).items()}
        assert said(facts, *want) == want
    finally:
        s.delete(album)


def test_a_video_has_the_preview_its_uploader_made(target, folder):
    """Upstream kept a video's still to its own web client. Without ffmpeg
    it has one only if the browser that uploaded the video sent it."""
    if target.get("target") != "enoiko":
        pytest.skip("Enoiko's own way to a still")
    s, url, _ = folder
    _put(s, url, "clip.mp4", VIDEO + uuid.uuid4().bytes)
    _put(s, url, "none.webm", b"\x1a\x45\xdf\xa3\x84\x42\x82\x84webm" + uuid.uuid4().bytes)
    api = requests.Session()
    api.headers.update(_token(target, "Alice"))
    r = api.get(f"{target['base_url']}/api/photos/resources",
                params={"limit": 200, "kind": "video"})
    [clip] = [i for i in r.json()["items"] if i["resource"]["name"] == "clip.mp4"]
    # Not 1904: its container says zero, which is no date.
    assert clip["sort_date"].startswith("2020-09-13T12:26:40")

    r = api.put(f"{target['base_url']}/api/files/{clip['resource']['id']}/thumbnail/preview",
                data=_jpeg(b"still"), headers={"Content-Type": "application/octet-stream"})
    assert r.status_code == 201, r.text
    facts = _facts(s, url)
    assert facts["clip.mp4"]["preview"] and not facts["none.webm"]["preview"]

    def preview(name):
        return s.get(f"{target['base_url']}/index.php/core/preview",
                     params={"fileId": facts[name]["id"], "x": 1024, "y": 1024, "a": 1})

    if shutil.which("ffmpeg"):
        # The server makes one itself. Regression: its folder for the copy
        # that ffmpeg reads did not exist.
        _put(s, url, "own.mp4", VIDEO + uuid.uuid4().bytes)
        facts = _until(lambda: _facts(s, url), lambda f: f["own.mp4"]["preview"])
        assert facts["own.mp4"]["preview"]
        assert preview("own.mp4").content[:3] == b"\xff\xd8\xff"

    r = preview("clip.mp4")
    assert (r.status_code, r.headers["Content-Type"]) == (200, "image/jpeg")
    assert r.content[:3] == b"\xff\xd8\xff"
    assert preview("none.webm").status_code == 404


def _link(s, one, other):
    body = (f"<d:propertyupdate {NS}><d:set><d:prop><nc:metadata-files-live-photo>{other}"
            "</nc:metadata-files-live-photo></d:prop></d:set></d:propertyupdate>")
    r = s.request("PROPPATCH", one, data=body)
    assert r.status_code == 207 and " 200 " in r.text


LIVE = (f"<d:propfind {NS}><d:prop><oc:fileid/><nc:hidden/><nc:metadata-files-live-photo/>"
        "</d:prop></d:propfind>")


def test_the_halves_of_a_live_photo_stay_together(target, folder):
    """The iOS app links the picture and its video. Would catch: a deleted or
    moved photo left its video behind, and every client showed both."""
    s, url, _ = folder
    assert s.request("MKCOL", f"{url}/sub").status_code == 201

    def halves(at=url):
        """Name → id, the other's id, hidden. As the iOS app reads it: the
        first propstat, by prefix."""
        r = s.request("PROPFIND", at, data=LIVE, headers={"Depth": "1"})
        out = {}
        for body in r.text.split("<d:response>")[1:]:
            first = body.split("</d:propstat>")[0]
            get = lambda n: (re.findall(rf"<{n}[^>]*>([^<]+)</{n}>", first) or [None])[0]  # noqa: E731,B023
            name = re.search(r"([^/<]*)/?</d:href>", body)[1]
            if "." in name:
                out[name] = (get("oc:fileid"), get("nc:metadata-files-live-photo"),
                             get("nc:hidden"))
        return out

    def linked(still, clip, at=url):
        found = halves(at)
        assert set(found) == {still, clip}
        (a, to_b, shown), (b, to_a, hidden) = found[still], found[clip]
        assert (to_b, to_a, shown, hidden) == (b, a, "false", "true")

    def go(verb, name, to=None):
        headers = {"Destination": f"{url}/{to}"} if to else {}
        return s.request(verb, f"{url}/{name}", headers=headers)

    _put(s, url, "I.jpg", _jpeg(b"live"))
    _put(s, url, "I.mov", VIDEO)
    ids = {n: v[0] for n, v in halves().items()}
    _link(s, f"{url}/I.jpg", ids["I.mov"])
    assert halves()["I.mov"][1:] == (None, "false")
    _link(s, f"{url}/I.mov", ids["I.jpg"])
    linked("I.jpg", "I.mov")

    assert go("MOVE", "I.jpg", "J.jpg").status_code == 201
    linked("J.jpg", "J.mov")
    assert go("MOVE", "J.mov", "sub/K.mov").status_code == 201
    assert halves() == {}
    linked("K.jpg", "K.mov", f"{url}/sub")
    assert go("MOVE", "sub/K.jpg", "K.jpg").status_code == 201
    # What would part them is refused, and nothing has moved.
    r = go("MOVE", "K.jpg", "K.png")
    assert r.status_code == 500 and "Failed to rename" in r.text
    _put(s, url, "taken.mov", b"other")
    assert go("MOVE", "K.jpg", "taken.jpg").status_code == 500
    r = go("COPY", "K.jpg", "taken.jpg")
    assert r.status_code == 403 and "Copy did not proceed" in r.text
    assert s.delete(f"{url}/taken.mov").status_code == 204
    linked("K.jpg", "K.mov")

    # A copy is a live photo of its own.
    assert go("COPY", "K.jpg", "sub/C.jpg").status_code == 201
    linked("C.jpg", "C.mov", f"{url}/sub")
    linked("K.jpg", "K.mov")

    # The video cannot go alone, the picture takes it along.
    assert s.delete(f"{url}/K.mov").status_code == 403
    assert s.delete(f"{url}/K.jpg").status_code == 204
    assert halves() == {}
    uid = target["users"]["Alice"]["login"]
    bin_ = f"{target['base_url']}/remote.php/dav/trashbin/{uid}"
    r = s.request("PROPFIND", f"{bin_}/trash", headers={"Depth": "1"}, data=(
        f"<d:propfind {NS}><d:prop><nc:trashbin-original-location/></d:prop></d:propfind>"))
    where = f"{url.rsplit('/', 1)[1]}/K.jpg"
    [href] = [re.search(r"<d:href>([^<]*)", b)[1] for b in r.text.split("<d:response>")
              if f"location>{where}<" in b]
    assert s.request("MOVE", target["base_url"] + href, headers={
        "Destination": f"{bin_}/restore/K.jpg"}).status_code == 201
    linked("K.jpg", "K.mov")
