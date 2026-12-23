"""What the files tree answers beyond plain WebDAV: sizes of folders, the
date of a file set afterwards, favourites below a folder, names that are too
long, and moving something onto the folder it is in.

Found by Nextcloud's own Behat suites (inplace/tests/nc-behat), measured on
the 35.0.4 reference (decisions nc-folder-sizes.md, nc-files-details.md).
"""

from __future__ import annotations

import time
import uuid
import xml.etree.ElementTree as ET

import pytest
import requests

D = "{DAV:}"
OC = "{http://owncloud.org/ns}"
NS = 'xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns" xmlns:nc="http://nextcloud.org/ns"'


class Tree:
    def __init__(self, target):
        u = target["users"]["Alice"]
        self.root = f"/remote.php/dav/files/{u['login']}/tree-{uuid.uuid4().hex[:8]}"
        self.base = target["base_url"]
        self.s = requests.Session()
        self.s.auth = (u["login"], u["app_password"])

    def url(self, path=""):
        return self.base + self.root + path

    def ask(self, method, path="", body=None, **headers):
        self.s.cookies.clear()
        return self.s.request(method, self.url(path), data=body, headers=headers)

    def props(self, path, *names, depth="0"):
        body = f"<d:propfind {NS}><d:prop>{''.join(f'<{n}/>' for n in names)}</d:prop></d:propfind>"
        r = self.ask("PROPFIND", path, body, Depth=depth)
        assert r.status_code == 207, r.text
        return {
            x.find(D + "href").text.split(self.root, 1)[1].strip("/"): {
                p.tag: p.text for p in x.find(f"{D}propstat/{D}prop")
            }
            for x in ET.fromstring(r.content)
        }

    def set(self, path, prop):
        body = f"<d:propertyupdate {NS}><d:set><d:prop>{prop}</d:prop></d:set></d:propertyupdate>"
        return self.ask("PROPPATCH", path, body)


@pytest.fixture
def tree(target):
    t = Tree(target)
    for d in ("", "/sub", "/sub/deep", "/other"):
        assert t.ask("MKCOL", d).status_code == 201
    for f, body in (("/a.txt", b"12345"), ("/sub/b.txt", b"123"), ("/sub/deep/c.txt", b"1234567")):
        assert t.ask("PUT", f, body).status_code == 201
    yield t
    t.ask("DELETE")


def test_the_size_of_a_folder(tree):
    def size():
        return {k: int(v[OC + "size"]) for k, v in tree.props("", "oc:size", depth="1").items()}

    # Children and the folder that holds them in one answer.
    assert size() == {"": 15, "sub": 10, "other": 0, "a.txt": 5}
    # Every change below counts, also the second time.
    tree.ask("PUT", "/sub/deep/c.txt", b"1")
    eventually(size, {"": 9, "sub": 4, "other": 0, "a.txt": 5})
    tree.ask("MOVE", "/sub/deep", Destination=tree.url("/other/deep"))
    eventually(size, {"": 9, "sub": 3, "other": 1, "a.txt": 5})
    tree.ask("DELETE", "/sub")
    eventually(size, {"": 6, "other": 1, "a.txt": 5})


def eventually(ask, answer):
    """Enoiko moves the state of the folders above a change a moment later."""
    for _ in range(40):
        if (got := ask()) == answer:
            return
        time.sleep(0.25)
    assert got == answer


def test_the_space_used_is_the_folders(tree):
    got = tree.props("/sub", "d:quota-used-bytes", "d:quota-available-bytes")["sub"]
    assert got[D + "quota-used-bytes"] == "10"
    # -3: no limit.
    left = int(got[D + "quota-available-bytes"])
    assert left == -3 or left > 0


@pytest.mark.parametrize("path", ["/a.txt", "/sub"])
@pytest.mark.parametrize("value", ["1500000000", "1500000000.7"])
def test_set_the_date(tree, path, value):
    before = tree.props(path, "d:getetag")[path[1:]][D + "getetag"]
    r = tree.set(path, f"<d:lastmodified>{value}</d:lastmodified>")
    assert r.status_code == 207
    assert "200 OK" in r.text and "403" not in r.text
    now = tree.props(path, "d:getlastmodified", "d:getetag")[path[1:]]
    assert now[D + "getlastmodified"].startswith("Fri, 14 Jul 2017 02:40:00")
    if path == "/a.txt":
        assert now[D + "getetag"] != before
        assert tree.ask("GET", path).content == b"12345"


def test_the_date_of_a_folder_stays(tree):
    # Enoiko moves a folder's date a moment after an upload into it, and did
    # so to a date set in between.
    for n in range(3):
        assert tree.ask("PUT", f"/sub/{n}.txt", b"x").status_code == 201
        assert tree.set("/sub", "<d:lastmodified>1500000000</d:lastmodified>").status_code == 207
        time.sleep(0.7)
        date = tree.props("/sub", "d:getlastmodified")["sub"][D + "getlastmodified"]
        assert date.startswith("Fri, 14 Jul 2017 02:40:00")


@pytest.mark.parametrize("value,date", [
    ("2222222222", "Sat, 02 Jun 2040 03:57:02"), ("253402300800", "Thu, 10 May 2446 22:38:55")])
def test_a_date_in_the_future_is_kept(tree, value, date):
    # Enoiko refused the upload, on every run of the client.
    assert tree.ask("PUT", "/ahead.txt", b"x", **{"X-OC-Mtime": value}).status_code == 201
    got = tree.props("/ahead.txt", "d:getlastmodified")["ahead.txt"][D + "getlastmodified"]
    assert got.startswith(date)


@pytest.mark.parametrize("value", ["abc", "5"])
def test_no_date(tree, value):
    r = tree.set("/a.txt", f"<d:lastmodified>{value}</d:lastmodified>")
    # The reference: 500 with InvalidArgumentException.
    assert r.status_code in (400, 500)
    assert "2017" not in tree.props("/a.txt", "d:getlastmodified")["a.txt"][D + "getlastmodified"]


def test_the_shown_date_is_read_only(tree):
    for prop in ("<d:getlastmodified>1500000000</d:getlastmodified>", "<d:lastmodified/>"):
        r = tree.set("/a.txt", prop)
        assert r.status_code == 207 and "403 Forbidden" in r.text


def test_favourites_below_a_folder(tree):
    for p in ("/sub", "/sub/b.txt", "/a.txt"):
        assert tree.set(p, "<oc:favorite>1</oc:favorite>").status_code == 207
    body = (
        f"<oc:filter-files {NS}><d:prop><oc:favorite/></d:prop>"
        "<oc:filter-rules><oc:favorite>1</oc:favorite></oc:filter-rules></oc:filter-files>"
    )

    def ask(path):
        r = tree.ask("REPORT", path, body)
        assert r.status_code == 207, r.text
        return {x.find(D + "href").text.split(tree.root, 1)[-1] for x in ET.fromstring(r.content)}

    # Folders without a slash at the end, unlike in a listing.
    assert ask("") == {"/sub", "/sub/b.txt", "/a.txt"}
    assert ask("/sub") == {"/sub", "/sub/b.txt"}
    assert ask("/other") == set()
    assert tree.ask("REPORT", "/a.txt", body).status_code == 415
    assert tree.ask("REPORT", "/nope", body).status_code == 404


def test_the_longest_name(tree):
    assert tree.ask("PUT", "/" + "b" * 250, b"x").status_code == 201
    for r in (
        tree.ask("PUT", "/" + "b" * 251, b"x"),
        # Bytes count, not letters.
        tree.ask("PUT", "/" + "ä" * 126, b"x"),
        tree.ask("MKCOL", "/" + "c" * 251),
        tree.ask("MOVE", "/a.txt", Destination=tree.url("/" + "d" * 251)),
    ):
        assert r.status_code == 400
        assert "Sabre\\Exception\\InvalidPath" in r.text
    assert tree.ask("GET", "/a.txt").content == b"12345"


def test_move_onto_the_folder_it_is_in(tree):
    r = tree.ask("MOVE", "/sub/b.txt", Destination=tree.url("/sub"), Overwrite="T")
    assert r.status_code == 403
    assert "Sabre\\DAV\\Exception\\Forbidden" in r.text
    # Into itself is the other way round.
    r = tree.ask("MOVE", "/sub", Destination=tree.url("/sub/deep/x"))
    assert r.status_code == 409
    assert tree.ask("GET", "/sub/deep/c.txt").status_code == 200


@pytest.mark.parametrize("name, reason", [
    ("tab\t", "Filename contains at least one invalid character"),
    ("back\\slash", '"\\" is not allowed inside a file or folder name.'),
    ("half.part", '".part" is a forbidden file type.'),
    ("half.FilePart", '".filepart" is a forbidden file type.'),
    (" ", "Empty filename is not allowed"),
])
def test_names_nextcloud_does_not_take(tree, name, reason):
    from html import unescape
    from urllib.parse import quote

    r = tree.ask("PUT", "/" + quote(name), b"x")
    assert r.status_code == 400
    assert reason in unescape(r.text)
    # These it does take.
    for fine in ("a:b*?", ".hidden", "CON", "x."):
        assert tree.ask("PUT", "/" + quote(fine), b"x").status_code == 201


def test_an_upload_with_a_part_missing(tree):
    uploads = tree.root.split("/tree-")[0].replace("/files/", "/uploads/") + f"/u-{uuid.uuid4().hex[:8]}"

    def up(method, path="", body=None, **headers):
        headers["Destination"] = tree.url("/big.bin")
        tree.s.cookies.clear()
        return tree.s.request(method, tree.base + uploads + path, data=body, headers=headers)

    assert up("MKCOL").status_code == 201
    assert up("PUT", "/1", b"abc").status_code == 201
    r = up("MOVE", "/.file", **{"OC-Total-Length": "9"})
    assert r.status_code == 400
    assert "do not sum up to 9 but to 3 bytes" in r.text
    assert tree.ask("GET", "/big.bin").status_code == 404
    assert up("PUT", "/2", b"defghi").status_code == 201
    assert up("MOVE", "/.file", **{"OC-Total-Length": "9"}).status_code == 201
    assert tree.ask("GET", "/big.bin").content == b"abcdefghi"


def test_dates_end_in_gmt(tree):
    assert tree.props("/a.txt", "d:getlastmodified")["a.txt"][D + "getlastmodified"].endswith(" GMT")
    assert tree.ask("GET", "/a.txt").headers["Last-Modified"].endswith(" GMT")


def _share(tree, session, path, **what):
    session.cookies.clear()
    r = session.post(
        f"{tree.base}/ocs/v2.php/apps/files_sharing/api/v1/shares",
        params={"format": "json"},
        headers={"OCS-APIRequest": "true"},
        data={"path": path, **what},
    )
    assert r.status_code == 200, r.text
    return r.json()["ocs"]["data"]


def _marks(session, url):
    session.cookies.clear()
    r = session.request(
        "PROPFIND", url, headers={"Depth": "0"},
        data=f"<d:propfind {NS}><d:prop><oc:share-types/><nc:sharees/></d:prop></d:propfind>",
    )
    assert r.status_code == 207, r.text
    root = ET.fromstring(r.content)
    nc = "{http://nextcloud.org/ns}"
    return (
        [t.text for t in root.iter(OC + "share-type")],
        [(s.findtext(nc + "id") or "", s.findtext(nc + "type")) for s in root.iter(nc + "sharee")],
    )


def test_share_marks(tree, target):
    """Regression it would catch: shared files without a mark in the apps,
    because upstream answers `oc:share-types` empty."""
    home = tree.root.split("/files/Alice")[1]
    assert _marks(tree.s, tree.url("/sub")) == ([], [])
    given = _share(tree, tree.s, home + "/sub", shareType=0, shareWith="bob", permissions=31)
    _share(tree, tree.s, home + "/sub", shareType=3)
    assert _marks(tree.s, tree.url("/sub")) == (["0", "3"], [("bob", "0"), ("", "3")])
    # Not what is inside, nor the folder it is in.
    assert _marks(tree.s, tree.url("/sub/b.txt")) == ([], [])
    assert _marks(tree.s, tree.url("")) == ([], [])
    # Who has it is told of the share with them, not of the link.
    bob = target["users"]["bob"]
    s = requests.Session()
    s.auth = (bob["login"], bob["app_password"])
    at = f"{tree.base}/remote.php/dav/files/bob{given['file_target']}"
    assert _marks(s, at) == (["0"], [("bob", "0")])
