"""Public links that take uploads, as in Nextcloud, over `public.php/dav`.
Measured on the 35.0.4 reference and passing against both sides.

Regressions it would catch: a visitor doing more than the link allows,
getting out of the shared folder, seeing or replacing what others put into an
upload-only link, or a link that allows more than whoever made it may.
"""

from __future__ import annotations

import json
import re
import uuid

import pytest
import requests

from test_resharing import OWNER, BOB, Person, _ok

XHR = {"X-Requested-With": "XMLHttpRequest"}


@pytest.fixture()
def alice(target):
    return Person(target, OWNER)


@pytest.fixture()
def folder(alice):
    path = f"/link-{uuid.uuid4().hex[:8]}"
    assert alice.dav("MKCOL", path).status_code == 201
    assert alice.dav("MKCOL", f"{path}/sub").status_code == 201
    assert alice.dav("PUT", f"{path}/f.txt", data=b"original").status_code == 201
    yield path
    alice.dav("DELETE", path)


class Visitor:
    """Someone with the link and no account."""

    def __init__(self, base, link, password=None):
        self.root = f"{base}/public.php/dav/files/{link['token']}"
        self.auth = ("anonymous", password) if password else None

    def do(self, method, path="", to=None, **headers):
        body = headers.pop("body", None)
        if to is not None:
            headers["Destination"] = to if "://" in to else self.root + to
        return requests.request(method, self.root + path, auth=self.auth, data=body,
                                headers={k.replace("_", "-"): v for k, v in headers.items()},
                                allow_redirects=False)

    def codes(self, *calls):
        return [self.do(*c[:2], **(c[2] if len(c) > 2 else {})).status_code for c in calls]


def _visitor(who, path, password=None, **kw):
    link = _ok(who.share(path, kind=3, **({"password": password} if password else {}), **kw))
    return Visitor(who.base, link, password), link


def _names(who, path):
    r = who.dav("PROPFIND", path, headers={"Depth": "1"})
    assert r.status_code == 207
    hrefs = [requests.utils.unquote(h) for h in re.findall("<d:href>([^<]*)", r.text)]
    return sorted(h.split(path, 1)[1] for h in hrefs if not h.endswith(f"{path}/"))


@pytest.mark.parametrize("asked, got", [
    ({}, 17), ({"permissions": 1}, 17), ({"permissions": 3}, 19), ({"permissions": 4}, 4),
    ({"permissions": 5}, 21), ({"permissions": 7}, 23), ({"permissions": 15}, 31),
    ({"permissions": 31}, 31), ({"publicUpload": "true"}, 31), ({"publicUpload": "false"}, 17),
    ({"permissions": 1, "publicUpload": "true"}, 31),
    ({"permissions": 0}, None), ({"permissions": 2}, None), ({"permissions": 6}, None),
    ({"permissions": 8}, None), ({"permissions": 14}, None),
])
def test_what_a_link_allows(alice, folder, asked, got):
    status, link = alice.share(folder, kind=3, **asked)
    if got is None:
        assert status == 400, link
        return
    assert (status, link["permissions"]) == (200, got)
    # The same words change an existing link, and the list tells it.
    plain = _ok(alice.share(folder, kind=3))
    if asked:
        assert _ok(alice.change(plain["id"], **asked))["permissions"] == got
    assert _ok(alice.change(link["id"], label="x"))["permissions"] == got
    assert alice.list(path=folder)[str(link["id"])]["permissions"] == got


def test_a_link_to_a_file_can_only_be_written(alice, folder):
    path = f"{folder}/f.txt"
    for bits, got in ((1, 17), (3, 19), (31, 19)):
        assert _ok(alice.share(path, kind=3, permissions=bits))["permissions"] == got
    for asked in ({"permissions": 4}, {"publicUpload": "true"}):
        assert alice.share(path, kind=3, **asked)[0] == 400

    reader, _ = _visitor(alice, path)
    assert reader.do("GET").content == b"original"
    assert reader.codes(("PUT", "", {"body": b"no"}), ("DELETE", "")) == [403, 403]
    writer, _ = _visitor(alice, path, permissions=3)
    r = writer.do("PROPFIND", Depth="0")
    assert r.status_code == 207 and "<d:getcontentlength>8</d:getcontentlength>" in r.text
    assert writer.do("PUT", body=b"changed").status_code == 204
    # Neither the file's neighbours nor its folder.
    assert writer.codes(("GET", "/f.txt"), ("PUT", "/x.txt", {"body": b"x"}), ("DELETE", "")) \
        == [404, 404, 403] or writer.do("PUT", "/x.txt", body=b"x").status_code >= 400
    assert alice.dav("GET", path).content == b"changed"
    assert _names(alice, folder) == ["/f.txt", "/sub/"]


def test_a_read_only_link_changes_nothing(alice, folder):
    v, _ = _visitor(alice, folder)
    r = v.do("PROPFIND", "/", Depth="1")
    assert r.status_code == 207
    base = "/public.php/dav/files/"
    assert all(h.startswith(base) for h in re.findall("<d:href>([^<]*)", r.text))
    assert v.do("GET", "/f.txt").content == b"original"
    assert v.codes(
        ("PUT", "/f.txt", {"body": b"no"}), ("PUT", "/new.txt", {"body": b"no"}),
        ("MKCOL", "/new"), ("DELETE", "/f.txt"), ("DELETE", "/"),
        ("MOVE", "/f.txt", {"to": "/g.txt"}), ("COPY", "/f.txt", {"to": "/g.txt"}),
    ) == [403] * 7
    assert _names(alice, folder) == ["/f.txt", "/sub/"]
    assert alice.dav("GET", f"{folder}/f.txt").content == b"original"


def test_a_link_to_edit_does_everything_inside(alice, folder):
    v, _ = _visitor(alice, folder, permissions=31)
    assert v.codes(
        ("PUT", "/n.txt", {"body": b"1"}), ("PUT", "/n.txt", {"body": b"2"}),
        ("MKCOL", "/d"), ("MKCOL", "/d"), ("PUT", "/none/x.txt", {"body": b"x"}),
        ("MOVE", "/n.txt", {"to": "/d/n.txt"}), ("COPY", "/d/n.txt", {"to": "/c.txt"}),
        ("COPY", "/d/n.txt", {"to": "/c.txt", "Overwrite": "F"}),
        ("DELETE", "/f.txt"), ("GET", "/f.txt"), ("DELETE", "/"),
    ) == [201, 204, 201, 405, 409, 201, 201, 412, 204, 404, 403]
    assert _names(alice, folder) == ["/c.txt", "/d/", "/sub/"]
    assert alice.dav("GET", f"{folder}/c.txt").content == b"2"


@pytest.mark.parametrize("bits, codes", [
    # new file, existing file, folder, rename, move away, copy, replace, delete
    (5, [201, 403, 201, 403, 403, 201, 403, 403]),
    (7, [201, 204, 201, 201, 403, 201, 403, 403]),
])
def test_a_link_in_between(alice, folder, bits, codes):
    v, _ = _visitor(alice, folder, permissions=bits)
    assert v.codes(
        ("PUT", "/a.txt", {"body": b"a"}), ("PUT", "/f.txt", {"body": b"b"}),
        ("MKCOL", "/d"), ("MOVE", "/f.txt", {"to": "/g.txt"}),
        ("MOVE", "/a.txt", {"to": "/sub/a.txt"}), ("COPY", "/a.txt", {"to": "/b.txt"}),
        ("COPY", "/a.txt", {"to": "/b.txt"}), ("DELETE", "/a.txt"),
    ) == codes


def test_an_upload_only_link_shows_and_replaces_nothing(alice, folder):
    v, link = _visitor(alice, folder, permissions=4)
    for method, path in (("PROPFIND", "/"), ("GET", "/f.txt"), ("GET", "/"), ("DELETE", "/f.txt"),
                         ("COPY", "/f.txt"), ("PROPPATCH", "/f.txt")):
        r = v.do(method, path, to="/x.txt") if method == "COPY" else v.do(method, path)
        assert r.status_code == 405, (method, path)
        assert "original" not in r.text
    r = v.do("PUT", "/f.txt", body=b"second")
    # Not even that the name was taken, or which file it became.
    assert r.status_code == 201 and "OC-FileId" not in r.headers
    assert v.codes(("PUT", "/f.txt", {"body": b"third"}), ("MKCOL", "/sub"), ("MKCOL", "/new"),
                   ("PUT", "/deep/er/x.txt", {"body": b"x"})) == [201] * 4
    assert alice.dav("GET", f"{folder}/f.txt").content == b"original"
    assert alice.dav("GET", f"{folder}/f (2).txt").content == b"second"
    assert alice.dav("GET", f"{folder}/f (3).txt").content == b"third"
    assert alice.dav("GET", f"{folder}/deep/er/x.txt").content == b"x"

    # Whoever says who they are gets a folder; one folder, in there.
    assert v.do("PUT", "/n.txt", body=b"n", X_NC_Nickname="J%C3%B6rg").status_code == 201
    assert alice.dav("GET", f"{folder}/Jörg/n.txt").content == b"n"
    for name in ("..", "a/b", ".hidden"):
        assert v.do("PUT", "/n.txt", body=b"n", X_NC_Nickname=name).status_code == 400, name

    # No other way in shows the folder either.
    s = requests.Session()
    for path in (f"/s/{link['token']}/download", f"/index.php/s/{link['token']}/preview"):
        assert b"original" not in s.get(alice.base + path).content

    # Allowed to read again, it reads again.
    assert _ok(alice.change(link["id"], permissions=17))["permissions"] == 17
    assert v.do("GET", "/f.txt").content == b"original"
    assert v.do("PUT", "/g.txt", body=b"g").status_code == 403


def test_nobody_leaves_the_shared_folder(alice, folder):
    v, _ = _visitor(alice, f"{folder}/sub", permissions=31)
    assert v.do("PUT", "/mine.txt", body=b"m").status_code == 201
    outside = f"{alice.base}/remote.php/dav/files/{alice.login}{folder}/stolen.txt"
    other, _ = _visitor(alice, folder, permissions=31)
    for to in (outside, "/../stolen.txt", "/%2e%2e/stolen.txt"):
        for method in ("MOVE", "COPY"):
            assert v.do(method, "/mine.txt", to=to).status_code >= 400, (method, to)
    # Nextcloud takes another link's address for its own; Enoiko refuses it.
    v.do("COPY", "/mine.txt", to=f"{other.root}/stolen.txt")
    for path in ("/%2e%2e/f.txt", "/..%2ff.txt", "/%2e%2e%2ff.txt"):
        assert v.do("GET", path).status_code >= 400
        assert v.do("PUT", path, body=b"no").status_code >= 400
    assert _names(alice, folder) == ["/f.txt", "/sub/"]
    assert alice.dav("GET", f"{folder}/f.txt").content == b"original"


def test_a_password_guards_every_method(alice, folder):
    password = "Nc-compat-link-9!"
    v, link = _visitor(alice, folder, password=password, permissions=31)
    for auth in (None, ("anonymous", "wrong")):
        who = Visitor(alice.base, link)
        who.auth = auth
        for call in (("PROPFIND", "/"), ("GET", "/f.txt"), ("PUT", "/x.txt", {"body": b"x"}),
                     ("DELETE", "/f.txt")):
            r = who.do(*call[:2], **(call[2] if len(call) > 2 else {}))
            assert r.status_code == 401 and "original" not in r.text, call
    assert v.codes(("GET", "/f.txt"), ("PUT", "/x.txt", {"body": b"x"})) == [200, 201]
    # A new password ends the old one at once.
    _ok(alice.change(link["id"], password=password + "x"))
    assert v.do("GET", "/f.txt").status_code == 401


def test_the_older_address_takes_the_token_as_the_user(alice, folder):
    _, link = _visitor(alice, folder, permissions=31)
    url = f"{alice.base}/public.php/webdav"
    auth = (link["token"], "")
    r = requests.request("PROPFIND", f"{url}/", auth=auth, headers={"Depth": "1"})
    assert r.status_code == 207
    assert "<d:href>/public.php/webdav/f.txt</d:href>" in r.text
    assert requests.put(f"{url}/w.txt", auth=auth, data=b"w").status_code == 201
    assert requests.get(f"{url}/w.txt", auth=auth).content == b"w"
    assert requests.get(f"{url}/w.txt", auth=("nobody", "")).status_code == 401


def test_a_deleted_link_is_over(alice, folder):
    for bits in (31, 4):
        v, link = _visitor(alice, folder, permissions=bits)
        assert v.do("PUT", "/a.txt", body=b"a").status_code == 201
        assert alice.withdraw(link["id"]) == 200
        assert v.do("PUT", "/b.txt", body=b"b").status_code >= 400
        assert v.do("PROPFIND", "/", Depth="0").status_code >= 400
    v, _ = _visitor(alice, f"{folder}/sub", permissions=4)
    assert alice.dav("DELETE", f"{folder}/sub").status_code == 204
    assert v.do("PUT", "/b.txt", body=b"b").status_code >= 400
    assert _names(alice, folder)[0] == "/a (2).txt"


@pytest.mark.parametrize("held, given, refused", [
    (17, [17], [4, 5, 31]),
    (21, [17, 4, 21], [3, 7, 31]),
    (31, [17, 4, 21, 23, 31], []),
])
def test_a_recipients_link_allows_no_more_than_they_have(target, alice, folder, held, given,
                                                         refused):
    bob = Person(target, BOB)
    _ok(alice.share(folder, bob, permissions=held))
    for bits in refused:
        assert bob.share(folder, kind=3, permissions=bits)[0] == 403, bits
    link = _ok(bob.share(folder, kind=3))
    for bits in refused:
        assert bob.change(link["id"], permissions=bits)[0] == 403, bits
    for bits in given:
        assert _ok(bob.change(link["id"], permissions=bits))["permissions"] == bits
    v = Visitor(bob.base, link)
    if held == 31:
        assert v.do("PUT", "/by-link.txt", body=b"b").status_code == 201
        assert alice.dav("GET", f"{folder}/by-link.txt").content == b"b"
    assert alice.list(path=folder, reshares="true")[str(link["id"])]["permissions"] == given[-1]


def test_a_link_that_only_takes_uploads_ends_with_its_makers_access(target, alice, folder):
    bob = Person(target, BOB)
    share = _ok(alice.share(folder, bob, permissions=31))
    v, link = _visitor(bob, folder, permissions=4)
    assert v.do("PUT", "/a.txt", body=b"a").status_code == 201
    assert alice.withdraw(share["id"]) == 200
    assert v.do("PUT", "/b.txt", body=b"b").status_code >= 400
    assert "/b.txt" not in _names(alice, folder)
    assert str(link["id"]) not in alice.list(path=folder, reshares="true")


def _signed_in(target, uid):
    if target.get("target") != "enoiko":
        pytest.skip("Enoiko's own pages and guards")
    cred = target["users"][uid]
    s = requests.Session()
    r = s.post(f"{target['base_url']}/api/auth/login",
               json={"username": cred["login"], "password": cred["password"]})
    assert r.status_code == 200, r.text
    s.cookies.clear()
    s.headers["Authorization"] = f"Bearer {r.json()['access_token']}"
    return s


def test_enoikos_pages_set_and_keep_what_a_link_allows(target, alice, folder):
    base = target["base_url"]
    me, other = _signed_in(target, OWNER), _signed_in(target, BOB)
    link = _ok(alice.share(folder, kind=3))
    # Enoiko's own pages name a link by its UUID; the OCS answer carries
    # Nextcloud's number, so look the link up by its token.
    page = me.get(f"{base}/api/shares", params={"per_page": 100}).json()
    items = page["items"] if isinstance(page, dict) else page
    [uid] = [i["id"] for i in items if i.get("token") == link["token"]]
    url, seen = f"{base}/api/nextcloud/links/{uid}", f"{base}/api/public-link/{link['token']}"
    assert me.get(url).json() == {"access": "read"}
    assert other.get(url).status_code == other.put(url, json={"access": "edit"}).status_code == 404
    assert requests.get(url).status_code == 401
    assert me.put(url, json={"access": "custom"}).status_code == 400

    # An upload-only link shows nothing on the ordinary way in either: the
    # visitor's ring is honoured there, and has to find no grant.
    visitor = requests.Session()
    shared = visitor.get(f"{base}/api/s/{link['token']}").json()["item_id"]
    listing = f"{base}/api/folders/{shared}/resources"
    names = lambda: visitor.get(listing).text
    assert "f.txt" in names()
    for access, bits, rights in (("drop", 4, [False, True, False, False]),
                                 ("edit", 31, [True] * 4),
                                 ("drop", 4, [False, True, False, False])):
        assert me.put(url, json={"access": access}).json() == {"access": access}
        assert alice.list(path=folder)[str(link["id"])]["permissions"] == bits
        got = requests.get(seen).json()
        assert [got[k] for k in ("read", "create", "update", "delete")] == rights
        assert ("f.txt" in names()) == rights[0]
        zipped = visitor.get(f"{base}/api/folders/{shared}/download")
        assert (zipped.status_code == 200) == rights[0]
        # The scope of a visitor does not grow anywhere else.
        assert visitor.post(f"{base}/api/folders", json={"name": "x", "parent_id": shared}
                            ).status_code >= 400
    assert me.put(url, json={"access": "read"}).status_code == 200
    assert "f.txt" in names()

    # No upload-only link to a file, which could only show that it is there.
    file = _ok(alice.share(f"{folder}/f.txt", kind=3))
    assert me.put(f"{base}/api/nextcloud/links/{file['id']}",
                  json={"access": "drop"}).status_code == 400


def test_the_link_pages_cookie_counts_only_for_its_own_scripts(target, alice, folder):
    base, password = target["base_url"], "Nc-compat-link-9!"
    _signed_in(target, OWNER)
    v, link = _visitor(alice, folder, password=password, permissions=31)
    page = requests.Session()
    r = page.post(f"{base}/api/s/{link['token']}/verify", json={"password": password})
    assert r.status_code == 200
    # Another site can make a browser send the cookie, not the header.
    assert page.delete(f"{v.root}/f.txt").status_code == 401
    assert page.delete(f"{v.root}/f.txt", headers=XHR).status_code == 204


def test_a_visitor_learns_nothing_about_the_owner(target, alice, folder):
    _signed_in(target, OWNER)
    v, _ = _visitor(alice, folder, permissions=31)
    r = v.do("PROPFIND", "/", Depth="1")
    assert alice.login.lower() not in r.text.lower().replace(folder, "")
    for r in (v.do("PUT", "/none/x.txt", body=b"x"), v.do("GET", "/none"),
              v.do("PUT", "/f.txt", body=b"x")):
        assert "Personal" not in r.text and "Personal" not in str(r.headers)


def test_a_download_limit_counts_here_too(target, alice, folder):
    _signed_in(target, OWNER)
    v, link = _visitor(alice, folder)
    r = alice.s.put(f"{alice.base}/ocs/v2.php/apps/files_downloadlimit/api/v1/{link['token']}/limit",
                    params={"format": "json"}, data={"limit": 2})
    assert r.status_code == 200
    assert v.codes(("GET", "/f.txt"), ("GET", "/f.txt"), ("GET", "/f.txt")) == [200, 200, 403]
    assert v.do("GET", "/f.txt", Range="bytes=0-3").status_code == 403
    assert v.do("PROPFIND", "/", Depth="1").status_code == 207


def test_uploads_of_one_name_at_once_are_all_kept(target, alice, folder):
    """The unit test beside it found a deadlock here: a second upload of a name
    being written stopped the server for every link."""
    from concurrent.futures import ThreadPoolExecutor

    _signed_in(target, OWNER)
    _, link = _visitor(alice, folder, permissions=4)
    url = f"{target['base_url']}/public.php/dav/files/{link['token']}/same.txt"
    with ThreadPoolExecutor(8) as pool:
        codes = list(pool.map(
            lambda n: requests.put(url, data=str(n).encode() * 50_000, timeout=30).status_code,
            range(8)))
    assert set(codes) == {201}
    names = _names(alice, folder)
    assert len([n for n in names if n.startswith("/same")]) == 8, names


class Parts:
    """A file sent in parts, by whoever has the link."""

    def __init__(self, base, link):
        self.name = f"web-file-upload-{uuid.uuid4().hex}"
        self.token = link["token"]
        self.root = f"{base}/public.php/dav/uploads/{self.token}/{self.name}"
        self.files = f"{base}/public.php/dav/files/{self.token}"

    def do(self, method, path="", **headers):
        body = headers.pop("body", None)
        return requests.request(method, self.root + path, data=body,
                                headers={k.replace("_", "-"): v for k, v in headers.items()})

    def send(self, *parts):
        assert self.do("MKCOL").status_code == 201
        for n, part in enumerate(parts, 1):
            assert self.do("PUT", f"/{n}", body=part).status_code == 201
        return self

    def finish(self, to, **headers):
        return self.do("MOVE", "/.file", Destination=self.files + to, **headers).status_code


def test_a_large_file_in_parts(target, alice, folder):
    base = target["base_url"]
    v, link = _visitor(alice, folder, permissions=31)
    parts = Parts(base, link).send(b"a" * 3000, b"b" * 5)
    r = parts.do("PROPFIND", Depth="1")
    assert r.status_code == 207
    hrefs = re.findall("<d:href>([^<]*)", r.text)
    # What a visitor resumes from: which parts are there, under their address.
    assert any(h.endswith(f"/uploads/{link['token']}/{parts.name}/1") for h in hrefs), hrefs
    assert not any("remote.php" in h or "link-" in h for h in hrefs)
    assert parts.do("GET", "/1").status_code == 405
    assert parts.finish("/big.bin", OC_Total_Length="9") == 400
    assert parts.finish("/big.bin", OC_Total_Length="3005") == 201
    assert alice.dav("GET", f"{folder}/big.bin").content == b"a" * 3000 + b"b" * 5
    assert parts.do("PROPFIND", Depth="0").status_code == 404
    # An existing file is replaced where the link may change it.
    assert Parts(base, link).send(b"new").finish("/f.txt") == 204
    assert alice.dav("GET", f"{folder}/f.txt").content == b"new"
    assert Parts(base, link).send(b"x").finish("/f.txt", Overwrite="F") == 412
    assert alice.dav("GET", f"{folder}/f.txt").content == b"new"
    # Given up.
    gone = Parts(base, link).send(b"x")
    assert gone.do("DELETE").status_code == 204
    assert gone.do("DELETE").status_code == 404


def test_parts_for_an_upload_only_link(target, alice, folder):
    base = target["base_url"]
    _, link = _visitor(alice, folder, permissions=4)
    assert Parts(base, link).send(b"new").finish("/f.txt") == 201
    assert Parts(base, link).send(b"hers").finish("/n.txt", X_NC_Nickname="J%C3%B6") == 201
    assert alice.dav("GET", f"{folder}/f.txt").content == b"original"
    assert _names(alice, folder)[:2] == ["/Jö/", "/f (2).txt"]
    assert alice.dav("GET", f"{folder}/Jö/n.txt").content == b"hers"


def test_parts_do_no_more_than_the_link_allows(target, alice, folder):
    base = target["base_url"]
    before = _names(alice, folder)
    for bits, to in ((17, "/new.txt"), (17, "/f.txt"), (21, "/f.txt"), (19, "/new.txt")):
        _, link = _visitor(alice, folder, permissions=bits)
        parts = Parts(base, link)
        # Nextcloud takes the parts of any link and refuses at the end.
        if parts.do("MKCOL").status_code == 201:
            assert parts.do("PUT", "/1", body=b"x").status_code == 201
        assert parts.finish(to) in (403, 404), bits
    _, link = _visitor(alice, f"{folder}/sub", permissions=31)
    for out in ("/../f.txt", "/%2e%2e/f.txt"):
        assert Parts(base, link).send(b"x").finish(out) >= 400
    assert _names(alice, folder) == before
    assert alice.dav("GET", f"{folder}/f.txt").content == b"original"
    _, link = _visitor(alice, folder, permissions=31, password="Nc-compat-link-9!")
    assert Parts(base, link).do("MKCOL").status_code == 401


def test_parts_belong_to_one_link(target, alice, folder):
    """On Nextcloud they belong to the owner, whose other links reach them."""
    _signed_in(target, OWNER)
    base = target["base_url"]
    _, one = _visitor(alice, folder, permissions=31)
    _, two = _visitor(alice, folder, permissions=31)
    mine = Parts(base, one).send(b"secret")
    other = Parts(base, two)
    other.root = other.root.replace(other.name, mine.name)
    assert other.do("PROPFIND", Depth="1").status_code == 404
    assert other.finish("/taken.txt") == other.do("DELETE").status_code == 404
    own = f"{base}/remote.php/dav/uploads/{alice.login}/own-{uuid.uuid4().hex}"
    assert alice.s.request("MKCOL", own).status_code == 201
    other.root = other.root.replace(mine.name, own.rsplit("/", 1)[1])
    assert other.do("PROPFIND", Depth="1").status_code == 404
    for name in ("..", ".x", "a%2Fb", "a%5Cb"):
        other.root = f"{base}/public.php/dav/uploads/{two['token']}/{name}"
        assert other.do("MKCOL").status_code >= 400
    # A link that takes nothing does not keep anything either.
    _, look = _visitor(alice, folder)
    assert Parts(base, look).do("MKCOL").status_code == 403


# ───────────────────────── file requests ─────────────────────────

REQUEST = '[{"scope":"fileRequest","key":"enabled","value":true}]'


def _attributes(share):
    return {(a["scope"], a["key"]): a["value"] for a in json.loads(share["attributes"] or "[]")}


def test_a_file_request_asks_everybody_for_a_name(alice, folder):
    # It was made as a link that takes uploads from anybody, all in one heap.
    v, link = _visitor(alice, folder, permissions=4, attributes=REQUEST)
    assert _attributes(link) == {("fileRequest", "enabled"): True}
    assert v.do("PUT", "/a.txt", body=b"a").status_code == 400
    assert v.do("PUT", "/a.txt", body=b"a", X_NC_Nickname="%20").status_code == 400
    assert v.do("MKCOL", "/d").status_code == 400
    for path in ("/a.txt", "/a.txt", "/d/e.txt"):
        assert v.do("PUT", path, body=b"a", X_NC_Nickname="Ann").status_code == 201
    assert _names(alice, folder) == ["/Ann/", "/f.txt", "/sub/"]
    assert _names(alice, f"{folder}/Ann") == ["/a (2).txt", "/a.txt", "/d/"]
    assert v.do("GET", "/Ann/a.txt", X_NC_Nickname="Ann").status_code == 405
    # Files have the names of the folder: it was refused with 409.
    assert v.do("PUT", "/a.txt/e.txt", body=b"a", X_NC_Nickname="Ann").status_code == 201
    assert _names(alice, f"{folder}/Ann/a (3).txt") == ["/e.txt"]

    # With more rights it is a link like others, and still a request after.
    assert _attributes(_ok(alice.change(link["id"], permissions=15)))
    assert v.do("PUT", "/b.txt", body=b"b").status_code == 201
    assert _attributes(_ok(alice.change(link["id"], permissions=4)))
    assert v.do("PUT", "/c.txt", body=b"c").status_code == 400
    off = REQUEST.replace("true", "false")
    assert _attributes(_ok(alice.change(link["id"], attributes=off))) in (
        {}, {("fileRequest", "enabled"): False})
    assert v.do("PUT", "/c.txt", body=b"c").status_code == 201
    assert alice.change(link["id"], attributes="nonsense")[0] == 400


def test_a_file_request_is_sent_to_several(alice, folder):
    """Nextcloud's dialog makes it without a recipient and adds them all."""
    status, share = alice.share(folder, kind=4, permissions=4, shareWith="", attributes=REQUEST)
    assert (status, share["share_type"], share["share_with"]) == (200, 4, "")
    both = ["a@elsewhere.example", "b@elsewhere.example"]
    emails = json.dumps([{"scope": "shareWith", "key": "emails", "value": both},
                         *json.loads(REQUEST)])
    changed = _ok(alice.change(share["id"], attributes=emails))
    assert _attributes(changed) == {("shareWith", "emails"): both, ("fileRequest", "enabled"): True}
    assert _attributes(alice.list(path=folder)[str(share["id"])]) == _attributes(changed)
