"""Photo albums: ``/remote.php/dav/photos/<uid>/``.

The mobile apps and the Photos app keep albums here. Upstream has none, so
every request answered 404 before the layer added them. The answers pinned
below are the Nextcloud 35.0.4 reference's; the file passes against both
(``--target-file .work/nextcloud.json``).
"""

from __future__ import annotations

import json
import re
import uuid
from html import escape, unescape

import pytest
import requests

from test_share_mounts import _group_with, _token

FIXTURE = bytes.fromhex(
    "89504e470d0a1a0a0000000d4948445200000001000000010802000000907753de"
    "0000000c49444154789c63f8cfc0000003010100c9fe92ef0000000049454e44ae426082"
)
NS = ('xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns" '
      'xmlns:nc="http://nextcloud.org/ns"')
PROPS = (f"<d:propfind {NS}><d:prop><d:resourcetype/><d:getetag/><d:getcontentlength/>"
         "<nc:nbItems/><nc:last-photo/><nc:location/><nc:dateRange/><nc:collaborators/>"
         "<nc:original-name/><nc:photos-collection-file-original-filename/>"
         "<nc:photos-album-file-origin/><nc:file-name/><oc:fileid/><oc:favorite/>"
         "<oc:permissions/></d:prop></d:propfind>")


def _session(target, uid):
    cred = target["users"][uid]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    dav = f"{target['base_url']}/remote.php/dav"
    return s, f"{dav}/files/{cred['login']}", f"{dav}/photos/{cred['login']}"


def _list(s, url, depth="1"):
    r = s.request("PROPFIND", url, data=PROPS, headers={"Depth": depth})
    assert r.status_code == 207, r.text
    out = []
    for body in re.findall(r"<d:response>(.*?)</d:response>", r.text, re.S):
        found = "".join(p for p in re.findall(r"<d:propstat>(.*?)</d:propstat>", body, re.S)
                        if " 200 " in p)
        props = {k: unescape(v) for k, v in
                 re.findall(r"<(?:d|nc|oc):([\w-]+)>([^<]*)</", found)}
        out.append((re.search(r"<d:href>([^<]*)", body).group(1), props, found))
    return out


def _patch(s, url, prop):
    body = f"<d:propertyupdate {NS}><d:set><d:prop>{prop}</d:prop></d:set></d:propertyupdate>"
    return s.request("PROPPATCH", url, data=body)


def test_home_has_albums_places_and_shared_albums(target):
    s, _, photos = _session(target, "Alice")
    home = _list(s, photos + "/")
    assert home[0][1]["nbItems"] == "3"
    assert len(home) == 4
    for empty in ("places", "sharedalbums"):
        [(_, props, _)] = _list(s, f"{photos}/{empty}/")
        assert props["nbItems"] == "0"
    # Nothing but albums can be created, and nobody else's home is there.
    assert s.request("MKCOL", photos + "/foo").status_code == 403
    _, _, other = _session(target, "bob")
    assert s.request("PROPFIND", other + "/albums/", headers={"Depth": "0"}).status_code in (403, 404)


def test_an_album_from_creation_to_deletion(target):
    s, files, photos = _session(target, "Alice")
    stem = f"pin-{uuid.uuid4().hex[:8]}"
    albums = f"{photos}/albums"
    album, renamed = f"{albums}/{stem}", f"{albums}/{stem} & mehr"
    first, second = f"{stem}-1.png", f"{stem}-2.png"

    def copy(name, to):
        return s.request("COPY", f"{files}/{name}", headers={"Destination": to}).status_code

    try:
        for name in (first, second):
            assert s.put(f"{files}/{name}", data=FIXTURE).status_code == 201
        assert s.request("MKCOL", album).status_code == 201
        assert s.request("MKCOL", album).status_code == 405
        assert s.request("MKCOL", f"{albums}/{stem}-none/sub").status_code == 409
        [(href, props, found)] = _list(s, album, "0")
        assert href.endswith(f"/albums/{stem}/")
        assert "<d:collection/>" in found
        assert props["nbItems"] == "0"
        assert props["last-photo"] == "-1"
        assert json.loads(props["dateRange"]) == {"start": None, "end": None}

        # A file is in an album once, whatever name the client gives it.
        assert copy(first, f"{album}/{first}") == 201
        assert copy(first, f"{album}/other.png") == 409
        assert copy(second, f"{album}/{second}") == 201
        assert copy(first, f"{albums}/{stem}-none/{first}") == 409
        assert s.request("COPY", files + "/", headers={
            "Destination": f"{album}/folder"}).status_code == 403

        entries = _list(s, album)
        assert entries[0][1]["nbItems"] == "2"
        dates = json.loads(entries[0][1]["dateRange"])
        assert dates["start"] <= dates["end"]
        items = {p["file-name"]: (h, p, f) for h, p, f in entries[1:]}
        assert set(items) == {first, second}
        href, props, found = items[first]
        assert href.endswith(f"/albums/{stem}/{props['fileid']}-{first}")
        assert props["getcontentlength"] == str(len(FIXTURE))
        assert props["photos-album-file-origin"] == "user"
        assert props["permissions"] == "GDNVW"
        assert props["favorite"] == "0"
        assert not props["getetag"].startswith('"')
        assert "<d:resourcetype/>" in found
        assert entries[0][1]["last-photo"] == items[second][1]["fileid"]

        photo = target["base_url"] + href
        r = s.get(photo)
        assert (r.status_code, r.content) == (200, FIXTURE)
        r = s.get(photo, headers={"Range": "bytes=0-3"})
        assert (r.status_code, r.content) == (206, FIXTURE[:4])

        # A favourite set here is a favourite of the file.
        assert _patch(s, photo, "<oc:favorite>1</oc:favorite>").status_code == 207
        assert _list(s, photo, "0")[0][1]["favorite"] == "1"
        assert _list(s, f"{files}/{first}", "0")[0][1]["favorite"] == "1"

        assert " 200 " in _patch(s, album, "<nc:location>M&#252;nster</nc:location>").text
        r = s.request("MOVE", album, headers={"Destination": renamed.replace(" ", "%20")
                                              .replace("&", "%26")})
        assert r.status_code == 201
        assert s.request("PROPFIND", album, headers={"Depth": "0"}).status_code == 404
        [(_, props, _)] = _list(s, renamed.replace("&", "%26"), "0")
        assert props["location"] == "Münster"
        album = renamed.replace("&", "%26")

        # Out of the album is not out of the files; out of the files is out
        # of the album.
        assert s.delete(photo.replace(f"/{stem}/", f"/{stem}%20%26%20mehr/")).status_code == 204
        assert s.get(f"{files}/{first}").status_code == 200
        assert s.delete(f"{album}/nope").status_code == 404
        assert _list(s, album)[0][1]["nbItems"] == "1"
        assert s.delete(f"{files}/{second}").status_code == 204
        assert len(_list(s, album)) == 1

        assert s.delete(albums).status_code == 403
        assert s.delete(album).status_code == 204
        assert s.get(f"{files}/{first}").status_code == 200
    finally:
        s.delete(album)
        for name in (first, second):
            s.delete(f"{files}/{name}")


def test_an_album_shows_only_what_its_owner_may_read(target):
    """Someone else's file cannot be put into an album."""
    s, _, photos = _session(target, "Alice")
    bob, bobs, _ = _session(target, "bob")
    name = f"pin-{uuid.uuid4().hex[:8]}"
    album = f"{photos}/albums/{name}"
    assert bob.put(f"{bobs}/{name}.png", data=FIXTURE).status_code == 201
    try:
        assert s.request("MKCOL", album).status_code == 201
        r = s.request("COPY", f"{bobs}/{name}.png", headers={"Destination": f"{album}/x.png"})
        assert r.status_code in (403, 404)
        assert len(_list(s, album)) == 1
    finally:
        s.delete(album)
        bob.delete(f"{bobs}/{name}.png")


def _share(s, album, *who):
    """Set whom ``album`` is shared with; 0 is a user, 1 a group."""
    people = [{"id": i, "label": i, "type": t} for i, t in who]
    return _patch(s, album, f"<nc:collaborators>{escape(json.dumps(people))}</nc:collaborators>")


def _people(entry):
    return re.findall(r"<nc:collaborator><id>([^<]*)</id><label>[^<]*</label>"
                      r"<type>(\d)</type></nc:collaborator>", entry[2])


def _names(s, album):
    return {p["file-name"] for _, p, _ in _list(s, album)[1:]}


def _put(s, files, name, album):
    assert s.put(f"{files}/{name}", data=FIXTURE).status_code in (201, 204)
    return s.request("COPY", f"{files}/{name}",
                     headers={"Destination": f"{album}/{name}"}).status_code


def test_an_album_shared_with_a_user(target):
    """Albums could not be shared: ``nc:collaborators`` was refused and
    ``sharedalbums/`` always empty."""
    alice, af, ap = _session(target, "Alice")
    bob, bf, bp = _session(target, "bob")
    owner, guest = target["users"]["Alice"]["login"], target["users"]["bob"]["login"]
    stem = f"pin-{uuid.uuid4().hex[:8]}"
    own, seen = f"{ap}/albums/{stem}", f"{bp}/sharedalbums/{stem} ({owner})"
    hers, his = f"{stem}-a.png", f"{stem}-b.png"

    def shared():
        return [p["original-name"] for _, p, _ in _list(bob, f"{bp}/sharedalbums/")[1:]]

    try:
        assert alice.request("MKCOL", own).status_code == 201
        assert _put(alice, af, hers, own) == 201
        assert f"{stem} ({owner})" not in shared()
        assert bob.request("PROPFIND", seen, headers={"Depth": "0"}).status_code == 404

        assert " 200 " in _share(alice, own, (guest, 0)).text
        assert _people(_list(alice, own, "0")[0]) == [(guest, "0")]
        assert f"{stem} ({owner})" in shared()
        entries = _list(bob, seen)
        assert entries[0][0].endswith(f"/sharedalbums/{stem}%20({owner})/")
        assert entries[0][1]["nbItems"] == "1"
        assert _people(entries[0]) == [(owner, "0")]
        [(href, props, _)] = entries[1:]
        assert props["file-name"] == hers
        assert "photos-collection-file-original-filename" not in props

        # The album opens the photo, and nothing else opens it.
        photo = target["base_url"] + href
        assert bob.get(photo).content == FIXTURE
        preview = target["base_url"] + "/index.php/{}" + f"&x=32&y=32"
        fid = props["fileid"]
        assert bob.get(preview.format(f"apps/photos/api/v1/preview/{fid}?a=1")).status_code == 200
        assert bob.get(preview.format(f"core/preview?fileId={fid}")).status_code == 404
        assert bob.get(f"{bf}/{hers}").status_code == 404
        assert _patch(bob, photo, "<oc:favorite>1</oc:favorite>").status_code == 403

        # Whoever is let in adds photos, and the owner sees them.
        assert _put(bob, bf, his, seen) == 201
        assert _put(bob, bf, his, seen) == 409
        assert _names(alice, own) == _names(bob, seen) == {hers, his}
        [mine] = [p for _, p, _ in _list(bob, seen)[1:] if p["file-name"] == his]
        assert mine["photos-collection-file-original-filename"] == f"/{his}"
        [(href, _, _)] = [e for e in _list(alice, own)[1:] if e[1]["file-name"] == his]
        assert alice.get(target["base_url"] + href).content == FIXTURE
        assert alice.get(f"{af}/{his}").status_code == 404

        # The album itself is the owner's.
        assert _share(bob, seen).status_code == 403
        assert _patch(bob, seen, "<nc:location>x</nc:location>").status_code == 403
        assert bob.request("MOVE", seen, headers={
            "Destination": f"{bp}/sharedalbums/{stem}"}).status_code == 403
        assert bob.request("MKCOL", f"{bp}/sharedalbums/{stem}").status_code == 403

        # Leaving takes along what one added, being let out too.
        assert bob.delete(seen).status_code == 204
        assert _people(_list(alice, own, "0")[0]) == []
        assert _names(alice, own) == {hers}
        _share(alice, own, (guest, 0))
        assert _put(bob, bf, his, seen) == 201
        assert " 200 " in _share(alice, own).text
        assert _names(alice, own) == {hers}
        assert f"{stem} ({owner})" not in shared()
        assert bob.get(photo).status_code == 404
        assert bob.get(preview.format(f"apps/photos/api/v1/preview/{fid}?a=1")).status_code == 404

        # Someone unknown: nothing changes.
        _share(alice, own, (guest, 0))
        assert _share(alice, own, (f"{stem}-nobody", 0)).status_code >= 400
        assert _people(_list(alice, own, "0")[0]) == [(guest, "0")]
    finally:
        alice.delete(own)
        alice.delete(f"{af}/{hers}")
        bob.delete(f"{bf}/{his}")


def test_an_app_password_shares_albums_only_with_the_sharing_scope(target):
    """An app password for files alone could share an album over DAV, while
    ``/api/photos/albums`` and the share API refused it."""
    if target.get("target") != "enoiko":
        pytest.skip("app passwords have no scopes on Nextcloud")
    s, _, photos = _session(target, "Alice")
    narrow = requests.Session()
    r = requests.post(f"{target['base_url']}/api/auth/app-passwords",
                      headers=_token(target, "Alice"),
                      json={"label": "no sharing", "scopes": "enoiko:files:rw,enoiko:sharing:ro"})
    assert r.status_code in (200, 201), r.text
    narrow.auth = (s.auth[0], r.json()["password"])
    album = f"{photos}/albums/pa-{uuid.uuid4().hex[:8]}"
    assert narrow.request("MKCOL", album).status_code == 201
    try:
        both = "<nc:location>Rome</nc:location><nc:collaborators>[]</nc:collaborators>"
        assert _patch(narrow, album, both).status_code == 403
        assert _share(narrow, album, ("bob", 0)).status_code == 403
        [entry] = _list(s, album, "0")
        props = entry[1]
        assert _people(entry) == [] and props.get("location", "") == ""
        # Everything else about the album stays possible, and with the scope
        # so does sharing.
        r = _patch(narrow, album, "<nc:location>Rome</nc:location>")
        assert r.status_code == 207 and " 200 " in r.text
        assert " 200 " in _share(s, album, ("bob", 0)).text
        [entry] = _list(s, album, "0")
        assert len(_people(entry)) == 1
        assert _share(narrow, album).status_code == 403
    finally:
        s.request("DELETE", album)


def test_an_album_shared_with_a_group(target):
    alice, _, ap = _session(target, "Alice")
    bob, bf, bp = _session(target, "bob")
    owner = target["users"]["Alice"]["login"]
    stem = f"pin-{uuid.uuid4().hex[:8]}"
    own, seen = f"{ap}/albums/{stem}", f"{bp}/sharedalbums/{stem} ({owner})"
    _, drop_group = _group_with(target, ["bob"], gid=stem)
    try:
        assert alice.request("MKCOL", own).status_code == 201
        assert " 200 " in _share(alice, own, (stem, 1)).text
        assert _people(_list(alice, own, "0")[0]) == [(stem, "1")]
        assert _people(_list(bob, seen, "0")[0]) == [(owner, "1")]
        assert _put(bob, bf, f"{stem}.png", seen) == 201
        assert _names(alice, own) == {f"{stem}.png"}
        # The share is the group's: a member only takes their photos back.
        assert bob.delete(seen).status_code == 204
        assert _names(bob, seen) == set()
        assert _put(bob, bf, f"{stem}.png", seen) == 201
        # What members added outlasts the group's share.
        _share(alice, own)
        assert bob.request("PROPFIND", seen, headers={"Depth": "0"}).status_code == 404
        assert _names(alice, own) == {f"{stem}.png"}
    finally:
        drop_group()
        alice.delete(own)
        bob.delete(f"{bf}/{stem}.png")


def test_an_album_with_a_public_link(target):
    alice, af, ap = _session(target, "Alice")
    base = target["base_url"]
    stem = f"pin-{uuid.uuid4().hex[:8]}"
    own, name = f"{ap}/albums/{stem}", f"{stem}.png"
    # Whoever has the link has no account.
    guest = requests.Session()

    def token():
        [(link, kind)] = _people(_list(alice, own, "0")[0])
        assert kind == "3"
        return link

    try:
        assert alice.request("MKCOL", own).status_code == 201
        assert _put(alice, af, name, own) == 201
        # The server chooses the token, and an album has one.
        assert " 200 " in _share(alice, own, ("mine", 3)).text
        link = token()
        assert re.fullmatch(r"\w{32}", link)
        _share(alice, own, ("other", 3), ("another", 3))
        assert re.fullmatch(r"\w{32}", link := token())

        public = f"{base}/remote.php/dav/photospublic/{link}"
        album, (href, photo, _) = _list(guest, public)
        assert album[0].endswith(f"/remote.php/dav/photospublic/{link}/")
        assert album[1]["original-name"] == stem and album[1]["nbItems"] == "1"
        # Not whose it is.
        assert _people(album) == []
        assert target["users"]["Alice"]["login"] not in album[2]
        assert (photo["file-name"], photo["permissions"]) == (name, "G")
        item, fid = base + href, photo["fileid"]
        assert guest.get(item).content == FIXTURE
        part = guest.get(item, headers={"Range": "bytes=0-9"})
        assert (part.status_code, part.content) == (206, FIXTURE[:10])

        photos = f"{base}/index.php/apps/photos"
        preview = f"{photos}/api/v1/publicPreview/{fid}?x=32&y=32&token="
        assert guest.get(preview + link).headers["Content-Type"].startswith("image/")
        assert guest.get(preview + "nope").status_code == 404
        assert guest.get(f"{photos}/api/v1/preview/{fid}?x=32&y=32").status_code == 401
        page = guest.get(f"{photos}/public/{link}")
        assert page.status_code == 200
        assert page.headers["Content-Type"].lower().startswith("text/html")

        for method, url in [("DELETE", item), ("DELETE", public), ("PUT", f"{public}/z.png"),
                            ("MKCOL", f"{public}/z"), ("MOVE", public)]:
            r = guest.request(method, url, headers={"Destination": f"{public}x"})
            assert r.status_code == 403, method
        assert _patch(guest, item, "<oc:favorite>1</oc:favorite>").status_code == 403
        assert guest.request("PROPFIND", f"{base}/remote.php/dav/photospublic/{stem}",
                             headers={"Depth": "0"}).status_code == 404

        # No link, no album; and the next link is another one.
        _share(alice, own)
        assert guest.get(item).status_code == 404
        assert guest.get(preview + link).status_code == 404
        _share(alice, own, (link, 3))
        assert token() != link
    finally:
        alice.delete(own)
        alice.delete(f"{af}/{name}")


def test_an_album_respects_the_policy_of_the_drive(target):
    """An album would be a way around ``forbid_public_links`` and
    ``forbid_sharing``, which upstream checks where links and grants are made."""
    if target.get("target") != "enoiko":
        pytest.skip("Nextcloud has no such policies")
    alice, af, ap = _session(target, "Alice")
    bob, _, bp = _session(target, "bob")
    base, h = target["base_url"], _token(target, "Alice")
    stem = f"pin-{uuid.uuid4().hex[:8]}"
    own, name = f"{ap}/albums/{stem}", f"{stem}.png"
    seen = f"{bp}/sharedalbums/{stem} ({target['users']['Alice']['login']})"
    [drive] = [d["id"] for d in requests.get(f"{base}/api/drives", headers=h).json()
               if d.get("default_for_user")]

    def policy(**changes):
        # An administrator's, for one's own personal drive too.
        r = requests.patch(f"{base}/api/drives/{drive}/policies", json=changes,
                           headers=_token(target, "admin"))
        assert r.status_code in (200, 204), r.text

    try:
        assert alice.request("MKCOL", own).status_code == 201
        assert _put(alice, af, name, own) == 201
        _share(alice, own, ("", 3), (target["users"]["bob"]["login"], 0))
        link = dict((t, i) for i, t in _people(_list(alice, own, "0")[0]))["3"]
        public = f"{base}/remote.php/dav/photospublic/{link}"
        guest = requests.Session()
        assert _names(guest, public) == _names(bob, seen) == {name}
        policy(forbid_public_links=True)
        assert _names(guest, public) == set()
        assert _names(bob, seen) == {name}
        policy(forbid_public_links=False, forbid_sharing=True)
        assert _names(guest, public) == _names(bob, seen) == set()
        assert _names(alice, own) == {name}
    finally:
        policy(forbid_public_links=False, forbid_sharing=False)
        alice.delete(own)
        alice.delete(f"{af}/{name}")


def test_the_same_albums_on_the_photo_page(target):
    """``/api/photos/albums``, which Enoiko's own photo page uses, shows the
    albums of the DAV tree and keeps to the same rules."""
    if target.get("target") != "enoiko":
        pytest.skip("Enoiko's own API")
    alice, af, ap = _session(target, "Alice")
    bob, bf, _ = _session(target, "bob")
    base, stem = target["base_url"], f"pin-{uuid.uuid4().hex[:8]}"
    api = f"{base}/api/photos/albums"
    hers, his = f"{stem}-a.png", f"{stem}-b.png"

    def call(who, method, url="", **kw):
        return requests.request(method, api + url, headers=_token(target, who), **kw)

    def me(who):
        return requests.get(f"{base}/api/auth/me",
                            headers=_token(target, who)).json()["full"]["user"]["id"]

    r = call("Alice", "POST", json={"name": stem})
    assert r.status_code == 201, r.text
    album = r.json()["id"]
    try:
        assert call("Alice", "POST", json={"name": stem}).status_code == 409
        assert call("Alice", "POST", json={"name": "a/b"}).status_code == 400
        assert _put(alice, af, hers, f"{ap}/albums/{stem}") == 201
        [photo] = call("Alice", "GET", f"/{album}/photos").json()
        assert (photo["name"], photo["added_by_me"]) == (hers, True)
        content = f"/{album}/photos/{photo['file_id']}/content?size="
        for size in ("preview", "large", "original"):
            assert call("Alice", "GET", content + size).status_code == 200

        # Bob sees nothing of it until he is let in, and then only the album.
        assert call("bob", "GET", f"/{album}/photos").status_code == 404
        assert call("bob", "GET", content + "original").status_code == 404
        r = call("Alice", "PUT", f"/{album}/collaborators", json={"collaborators": [
            {"kind": "user", "id": me("bob")}, {"kind": "link"}]})
        assert r.status_code == 200, r.text
        assert {c["kind"] for c in r.json()["collaborators"]} == {"user", "link"}
        [seen] = [a for a in call("bob", "GET").json() if a["id"] == album]
        assert (seen["own"], seen["photo_count"], seen["collaborators"]) == (False, 1, [])
        assert call("bob", "GET", content + "original").content == FIXTURE
        file = f"{base}/api/files/{photo['file_id']}"
        assert requests.get(file, headers=_token(target, "bob")).status_code == 404
        for method, url, body in [
            ("PATCH", "", {"name": "mine"}),
            ("PATCH", "", {"location": "here"}),
            ("PUT", "/collaborators", {"collaborators": []}),
        ]:
            assert call("bob", method, f"/{album}{url}", json=body).status_code == 403

        # He adds his own photos, and cannot pass on hers.
        assert bob.put(f"{bf}/{his}", data=FIXTURE).status_code in (201, 204)
        own = _list(bob, f"{bf}/{his}", "0")[0][1]["fileid"]
        r = call("bob", "POST", json={"name": stem})
        copy = r.json()["id"]
        r = call("bob", "POST", f"/{copy}/photos", json={"file_ids": [photo["file_id"]]})
        assert r.json() == {"added": 0, "refused": 1}
        assert call("bob", "DELETE", f"/{copy}").status_code == 204
        assert bob.request("COPY", f"{bf}/{his}", headers={
            "Destination": f"{base}/remote.php/dav/photos/bob/sharedalbums/"
                           f"{stem}%20({target['users']['Alice']['login']})/{own}"}).status_code == 201
        [added] = [p for p in call("Alice", "GET", f"/{album}/photos").json() if not p["added_by_me"]]
        assert added["name"] == his

        # A rename never replaces another album, as a DAV MOVE would.
        other = call("Alice", "POST", json={"name": f"{stem}-2"}).json()["id"]
        assert call("Alice", "PATCH", f"/{other}", json={"name": stem}).status_code == 409
        r = call("Alice", "PATCH", f"/{other}", json={"location": " here "})
        assert (r.json()["name"], r.json()["location"]) == (f"{stem}-2", "here")
        assert call("Alice", "DELETE", f"/{other}").status_code == 204

        # Leaving takes his photo along.
        assert call("bob", "DELETE", f"/{album}").status_code == 204
        assert [p["name"] for p in call("Alice", "GET", f"/{album}/photos").json()] == [hers]
        assert call("Alice", "DELETE", f"/{album}/photos/{photo['file_id']}").status_code == 204
        assert alice.get(f"{af}/{hers}").status_code == 200
    finally:
        call("Alice", "DELETE", f"/{album}")
        alice.delete(f"{af}/{hers}")
        bob.delete(f"{bf}/{his}")


def _drop_uploads(s, files, stem):
    r = s.request("PROPFIND", f"{files}/Photos/", headers={"Depth": "1"})
    for href in re.findall(r"<d:href>([^<]*)", r.text):
        if stem in href:
            s.delete(f"{files}/Photos/{href.rsplit('/', 1)[1]}")


def test_an_upload_into_an_album_is_a_file_and_a_photo(target):
    s, files, photos = _session(target, "Alice")
    stem = f"up-{uuid.uuid4().hex[:8]}"
    album = f"{photos}/albums/{stem}"
    stored = []

    def put(name, data=FIXTURE, **headers):
        r = s.put(f"{album}/{name}", data=data, headers=headers)
        if r.status_code == 201:
            stored.append(r.headers["OC-FileId"])
        return r

    def listed():
        return {p["fileid"]: (h, p) for h, p, _ in _list(s, album)[1:]}

    try:
        assert put(f"{stem}.png").status_code == 404
        assert s.request("MKCOL", album).status_code == 201
        assert s.put(f"{photos}/albums/{stem}.png", data=FIXTURE).status_code == 403

        # The file is in the folder Photos and in the album.
        r = put(f"{stem}.png")
        assert (r.status_code, bool(r.headers.get("ETag"))) == (201, True)
        # A taken name gets a number: an upload never replaces another photo.
        assert put(f"{stem}.png", FIXTURE + b"2").status_code == 201
        assert put(f"{stem}.png", **{"If-None-Match": "*"}).status_code == 201
        seen = listed()
        assert list(seen) == stored
        paths = [p["photos-collection-file-original-filename"] for _, p in seen.values()]
        assert paths == [f"/Photos/{stem}{n}.png" for n in ("", " (2)", " (3)")]
        assert s.get(f"{files}{paths[1]}").content == FIXTURE + b"2"

        # The name the album lists a photo under is the photo.
        first = target["base_url"] + seen[stored[0]][0]
        assert s.put(first, data=b"new").status_code == 204
        assert s.get(f"{files}{paths[0]}").content == b"new"
        assert s.put(first, data=b"no", headers={"If-Match": '"other"'}).status_code == 412
        # Its number with another name is not: that is the client's own file.
        r = put(f"{stored[0]}-{stem}-beach.png", b"beach")
        assert (r.status_code, len(listed())) == (201, 4)
        assert s.get(first).content == b"new"
        assert put(f"{stem}-part.png", **{"Content-Range": "bytes 0-3/9"}).status_code == 400
    finally:
        s.delete(album)
        _drop_uploads(s, files, stem)


def test_an_upload_into_someone_elses_album_stays_the_uploaders(target):
    alice, af, aphotos = _session(target, "Alice")
    bob, bf, bphotos = _session(target, "bob")
    owner, guest = (target["users"][u]["login"] for u in ("Alice", "bob"))
    stem = f"upsh-{uuid.uuid4().hex[:8]}"
    own = f"{aphotos}/albums/{stem}"
    seen = f"{bphotos}/sharedalbums/{stem}%20({owner})"
    try:
        assert alice.request("MKCOL", own).status_code == 201
        assert alice.put(f"{own}/{stem}-a.png", data=FIXTURE).status_code == 201
        assert " 200 " in _share(alice, own, (guest, 0)).text
        assert bob.put(f"{seen}/{stem}-b.png", data=FIXTURE).status_code == 201
        assert bob.get(f"{bf}/Photos/{stem}-b.png").status_code == 200
        assert alice.get(f"{af}/Photos/{stem}-b.png").status_code == 404
        assert _names(alice, own) == {f"{stem}-a.png", f"{stem}-b.png"}
        # The reference answers 500 here. Nothing changes on either.
        [hers] = [h for h, p, _ in _list(bob, seen)[1:] if p["file-name"] == f"{stem}-a.png"]
        assert bob.put(target["base_url"] + hers, data=b"over").status_code in (403, 500)
        assert alice.get(f"{af}/Photos/{stem}-a.png").content == FIXTURE
    finally:
        alice.delete(own)
        _drop_uploads(alice, af, stem)
        _drop_uploads(bob, bf, stem)
