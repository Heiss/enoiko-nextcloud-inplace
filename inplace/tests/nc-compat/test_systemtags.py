"""System tags: ``/remote.php/dav/systemtags/`` and ``systemtags-relations``.

Upstream has no tags, so every request here answered 404 before the layer
added them. The answers pinned below are the Nextcloud 35.0.4 reference's,
measured with the same requests; the file passes against both
(``--target-file .work/nextcloud.json`` runs it against the reference).
Tag ids differ between the two sides, so this is a pin test, not a
golden-file scenario.
"""

from __future__ import annotations

import re
import uuid

import requests

JSON = {"Content-Type": "application/json"}
PROPS = ('<?xml version="1.0"?><d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns" '
         'xmlns:nc="http://nextcloud.org/ns"><d:prop><oc:id/><oc:display-name/>'
         "<oc:user-visible/><oc:user-assignable/><oc:can-assign/><nc:color/></d:prop></d:propfind>")


def _session(target, uid):
    cred = target["users"][uid]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    return s, cred["login"]


def _create(s, base, name, visible=True, assignable=True):
    return s.post(f"{base}/remote.php/dav/systemtags/", headers=JSON,
                  json={"name": name, "userVisible": visible, "userAssignable": assignable})


def _names(s, url):
    r = s.request("PROPFIND", url, data=PROPS, headers={"Depth": "1"})
    assert r.status_code == 207, r.text
    return re.findall(r"<oc:display-name>([^<]*)</oc:display-name>", r.text)


def test_system_tags(target):
    base = target["base_url"]
    admin, _ = _session(target, "admin")
    bob, bob_login = _session(target, "bob")
    alice, _ = _session(target, "Alice")
    tags = f"{base}/remote.php/dav/systemtags/"
    stem = f"pin-{uuid.uuid4().hex[:8]}"
    created: list[str] = []
    folder = f"{base}/remote.php/dav/files/{bob_login}/{stem}"
    try:
        # Any account creates a visible, assignable tag; the name is trimmed.
        r = _create(bob, base, f"  {stem}-a  ")
        assert r.status_code == 201, r.text
        loc = r.headers["Content-Location"]
        assert re.fullmatch(r"/remote\.php/dav/systemtags/\d+", loc), loc
        tag_id = loc.rsplit("/", 1)[1]
        created.append(tag_id)
        # Names are unique regardless of case.
        assert _create(bob, base, f"{stem}-A".upper()).status_code == 409
        # Restricted or invisible tags: admins only, refused with 400.
        assert _create(bob, base, f"{stem}-r", assignable=False).status_code == 400
        assert _create(bob, base, f"{stem}-h", visible=False).status_code == 400
        assert bob.post(tags, headers=JSON, json={"userVisible": True}).status_code == 400
        assert bob.post(tags, headers={"Content-Type": "text/plain"},
                        data='{"name":"x"}').status_code == 415
        r = _create(admin, base, f"{stem}-hidden", visible=False, assignable=False)
        assert r.status_code == 201, r.text
        hidden_id = r.headers["Content-Location"].rsplit("/", 1)[1]
        created.append(hidden_id)

        listed = _names(bob, tags)
        assert f"{stem}-a" in listed
        assert f"{stem}-hidden" not in listed
        assert f"{stem}-hidden" in _names(admin, tags)
        assert bob.request("PROPFIND", f"{tags}{hidden_id}",
                           headers={"Depth": "0"}).status_code == 404
        one = bob.request("PROPFIND", f"{tags}{tag_id}", data=PROPS, headers={"Depth": "0"})
        assert one.status_code == 207
        assert f"<d:href>/remote.php/dav/systemtags/{tag_id}/</d:href>" in one.text
        assert "<oc:can-assign>true</oc:can-assign>" in one.text

        # Only an admin renames or deletes a tag.
        rename = ('<d:propertyupdate xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns" '
                  'xmlns:nc="http://nextcloud.org/ns"><d:set><d:prop>'
                  f"<oc:display-name>{stem}-b</oc:display-name><nc:color>00ff00</nc:color>"
                  "</d:prop></d:set></d:propertyupdate>")
        assert bob.request("PROPPATCH", f"{tags}{tag_id}", data=rename).status_code == 403
        assert bob.delete(f"{tags}{tag_id}").status_code == 403
        r = admin.request("PROPPATCH", f"{tags}{tag_id}", data=rename)
        assert r.status_code == 207 and "200 OK" in r.text, r.text
        one = bob.request("PROPFIND", f"{tags}{tag_id}", data=PROPS, headers={"Depth": "0"})
        assert f"<oc:display-name>{stem}-b</oc:display-name>" in one.text
        assert "<nc:color>00ff00</nc:color>" in one.text

        # Assignments on a file bob owns.
        assert bob.request("MKCOL", folder).status_code == 201
        r = bob.put(f"{folder}/t.txt", data=b"x")
        nc_id = int(r.headers["OC-FileId"][:8])
        rel = f"{base}/remote.php/dav/systemtags-relations/files/{nc_id}"
        etag0 = re.search(r"getetag>([^<]*)<", bob.request(
            "PROPFIND", f"{tags}{tag_id}", headers={"Depth": "0"}).text).group(1)
        assert bob.put(f"{rel}/{tag_id}").status_code == 201
        assert bob.put(f"{rel}/{tag_id}").status_code == 409
        assert bob.put(f"{rel}/999999").status_code == 412
        assert bob.put(f"{rel}/{hidden_id}").status_code == 412
        etag1 = re.search(r"getetag>([^<]*)<", bob.request(
            "PROPFIND", f"{tags}{tag_id}", headers={"Depth": "0"}).text).group(1)
        assert etag0 != etag1, "assigning must move the tag's ETag"
        r = bob.request("PROPFIND", rel, data=PROPS, headers={"Depth": "1"})
        assert r.status_code == 207
        assert f"<d:href>/remote.php/dav/systemtags-relations/files/{nc_id}/</d:href>" in r.text
        assert f"<d:href>/remote.php/dav/systemtags-relations/files/{nc_id}/{tag_id}</d:href>" in r.text
        assert f"<oc:display-name>{stem}-b</oc:display-name>" in r.text
        # Somebody without access to the file sees nothing of it.
        assert alice.request("PROPFIND", rel, headers={"Depth": "1"}).status_code == 404

        assert bob.delete(f"{rel}/{tag_id}").status_code == 204
        assert bob.delete(f"{rel}/{tag_id}").status_code == 404
        assert _names(bob, rel) == []
        # Tagging a folder works the same way.
        r = bob.request("PROPFIND", folder, headers={"Depth": "0"},
                        data='<d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">'
                             "<d:prop><oc:fileid/></d:prop></d:propfind>")
        folder_id = re.search(r"<oc:fileid>(\d+)</oc:fileid>", r.text).group(1)
        frel = f"{base}/remote.php/dav/systemtags-relations/files/{folder_id}"
        assert bob.put(f"{frel}/{tag_id}").status_code == 201
        assert _names(bob, frel) == [f"{stem}-b"]
    finally:
        bob.request("DELETE", folder)
        for t in created:
            admin.delete(f"{tags}{t}")


def test_a_tag_for_some_groups(target):
    """A restricted tag that the members of a group may assign.

    Regression it would catch: Enoiko ignored the groups, so nobody but an
    administrator could use such a tag after the move.
    """
    base = target["base_url"]
    admin, _ = _session(target, "admin")
    bob, bob_login = _session(target, "bob")
    alice, alice_login = _session(target, "Alice")
    cred = target["users"]["admin"]
    api = dict(auth=(cred["login"], cred["password"]), headers={"OCS-APIRequest": "true"})
    ocs = f"{base}/ocs/v2.php/cloud"
    tags = f"{base}/remote.php/dav/systemtags/"
    group = f"pin-{uuid.uuid4().hex[:8]}"
    ask = ('<d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns"><d:prop>'
           "<oc:groups/><oc:can-assign/></d:prop></d:propfind>")
    tag = None

    def groups():
        r = admin.request("PROPFIND", f"{tags}{tag}", data=ask, headers={"Depth": "0"})
        assert r.status_code == 207, r.text
        return re.search(r"<oc:groups>([^<]*)</oc:groups>|<oc:groups/>", r.text).group(1) or ""

    def change(props):
        r = admin.request("PROPPATCH", f"{tags}{tag}", data=(
            '<d:propertyupdate xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns"><d:set><d:prop>'
            f"{props}</d:prop></d:set></d:propertyupdate>"))
        assert r.status_code == 207 and "200 OK" in r.text, r.text

    def can_assign(s):
        r = s.request("PROPFIND", f"{tags}{tag}", data=PROPS, headers={"Depth": "0"})
        return re.search(r"<oc:can-assign>(\w+)<", r.text).group(1) == "true"

    def assign(s, login):
        url = f"{base}/remote.php/dav/files/{login}/{group}.txt"
        r = s.put(url, data=b"x")
        rel = f"{base}/remote.php/dav/systemtags-relations/files/{int(r.headers['OC-FileId'][:8])}/{tag}"
        status = s.put(rel).status_code
        shown = s.request("PROPFIND", url, data=FILE_PROPS, headers={"Depth": "0"}).text
        if status == 201:
            assert 'oc:can-assign="true"' in shown, shown
            assert s.delete(rel).status_code == 204
        return status

    try:
        requests.post(f"{ocs}/groups", data={"groupid": group}, **api)
        r = requests.post(f"{ocs}/users/{bob_login}/groups", data={"groupid": group}, **api)
        assert r.status_code == 200, r.text
        new = {"name": group, "userVisible": True, "userAssignable": False, "groups": f"{group}|nobody"}
        assert bob.post(tags, headers=JSON, json=new).status_code == 400
        r = admin.post(tags, headers=JSON, json=new)
        assert r.status_code == 201, r.text
        tag = r.headers["Content-Location"].rsplit("/", 1)[1]
        assert set(groups().split("|")) == {group, "nobody"}

        assert (can_assign(bob), can_assign(alice)) == (True, False)
        assert assign(bob, bob_login) == 201
        assert assign(alice, alice_login) == 403
        # Whom a tag is for is for administrators to know.
        for url, depth in ((f"{tags}{tag}", "0"), (tags, "1")):
            assert bob.request("PROPFIND", url, data=ask, headers={"Depth": depth}).status_code == 403

        change("<oc:user-assignable>true</oc:user-assignable>")
        assert groups() == ""
        assert assign(alice, alice_login) == 201
        change("<oc:user-assignable>false</oc:user-assignable>")
        assert set(groups().split("|")) == {group, "nobody"}
        # A hidden tag is for administrators, whatever groups it names.
        change("<oc:user-visible>false</oc:user-visible>")
        assert assign(bob, bob_login) == 412
        change("<oc:user-visible>true</oc:user-visible><oc:groups></oc:groups>")
        assert groups() == ""
        assert assign(bob, bob_login) == 403
    finally:
        if tag:
            admin.delete(f"{tags}{tag}")
        requests.delete(f"{ocs}/groups/{group}", **api)
        for s, login in ((bob, bob_login), (alice, alice_login)):
            s.delete(f"{base}/remote.php/dav/files/{login}/{group}.txt")


FILE_PROPS = ('<?xml version="1.0"?><d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns" '
              'xmlns:nc="http://nextcloud.org/ns"><d:prop><oc:fileid/><nc:system-tags/></d:prop></d:propfind>')


def _filter(s, url, *tag_ids):
    rules = "".join(f"<oc:systemtag>{t}</oc:systemtag>" for t in tag_ids)
    return s.request("REPORT", url, data=(
        '<oc:filter-files xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns" '
        'xmlns:nc="http://nextcloud.org/ns"><d:prop><oc:fileid/><nc:system-tags/></d:prop>'
        f"<oc:filter-rules>{rules}</oc:filter-rules></oc:filter-files>"))


def _by_href(text):
    out = {}
    for r in re.findall(r"<d:response>(.*?)</d:response>", text, re.S):
        href = re.search(r"<d:href>([^<]*)</d:href>", r).group(1).rstrip("/").rsplit("/", 1)[1]
        out[href] = re.findall(r'oc:id="(\d+)"[^>]*>([^<]*)</nc:system-tag>', r)
    return out


def test_tags_in_file_listing_and_filter(target):
    """``nc:system-tags`` in a files PROPFIND, and the ``oc:systemtag`` filter.

    Regression it would catch: the Files app's tag column and its "Tags"
    view read these two; without them a tagged file looked untagged, and
    filtering by a tag found nothing.
    """
    base = target["base_url"]
    bob, bob_login = _session(target, "bob")
    stem = f"pin-{uuid.uuid4().hex[:8]}"
    folder = f"{base}/remote.php/dav/files/{bob_login}/{stem}"
    created: list[str] = []
    try:
        assert bob.request("MKCOL", folder).status_code == 201
        for n in ("a.txt", "b.txt"):
            assert bob.put(f"{folder}/{n}", data=n.encode()).status_code in (201, 204)
        for n in ("t1", "t2"):
            r = _create(bob, base, f"{stem}-{n}")
            assert r.status_code == 201, r.text
            created.append(r.headers["Content-Location"].rsplit("/", 1)[1])
        t1, t2 = created

        def fileid(url):
            r = bob.request("PROPFIND", url, data=FILE_PROPS, headers={"Depth": "0"})
            return re.search(r"<oc:fileid>(\d+)</oc:fileid>", r.text).group(1)
        rel = f"{base}/remote.php/dav/systemtags-relations/files"
        a, d = fileid(f"{folder}/a.txt"), fileid(folder)
        for obj, tag in ((a, t1), (a, t2), (d, t1)):
            assert bob.put(f"{rel}/{obj}/{tag}").status_code == 201

        r = bob.request("PROPFIND", f"{folder}/", data=FILE_PROPS, headers={"Depth": "1"})
        assert r.status_code == 207
        listed = _by_href(r.text)
        assert listed[stem] == [(t1, f"{stem}-t1")], listed
        assert listed["a.txt"] == [(t1, f"{stem}-t1"), (t2, f"{stem}-t2")], listed
        assert listed["b.txt"] == [], listed
        assert "<nc:system-tags/>" in r.text

        # One rule: both tagged nodes. Two rules: only the node with both.
        r = _filter(bob, f"{base}/remote.php/dav/files/{bob_login}/", t1)
        assert r.status_code == 207, r.text
        assert set(_by_href(r.text)) == {stem, "a.txt"}
        assert _by_href(r.text)["a.txt"] == [(t1, f"{stem}-t1"), (t2, f"{stem}-t2")]
        r = _filter(bob, f"{base}/remote.php/dav/files/{bob_login}/", t1, t2)
        assert set(_by_href(r.text)) == {"a.txt"}
        # A tag that does not exist is a precondition failure, not an empty list.
        assert _filter(bob, f"{base}/remote.php/dav/files/{bob_login}/", "999999").status_code == 412
    finally:
        bob.request("DELETE", folder)
        admin, _ = _session(target, "admin")
        for t in created:
            admin.delete(f"{base}/remote.php/dav/systemtags/{t}")
