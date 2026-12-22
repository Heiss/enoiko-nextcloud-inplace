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
