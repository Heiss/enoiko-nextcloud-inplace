"""WebDAV SEARCH at /remote.php/dav/, as the phone apps send it.

The Android and iOS apps fill their media tab, search, "recently
modified" and favourites with basicsearch queries. Regression it would
catch: upstream read the first literal of any query as a file name, so
the media tab stayed empty and a date was searched for as a name
(decision ``nc-dav-search.md``). Runs against the reference too.
"""

from __future__ import annotations

import re
import uuid

import pytest
import requests

LIKE = "<d:like><d:prop>{p}</d:prop><d:literal>{v}</d:literal></d:like>"
CMP = "<d:{op}><d:prop>{p}</d:prop><d:literal>{v}</d:literal></d:{op}>"
BY_MTIME = "<d:order><d:prop><d:getlastmodified/></d:prop><d:descending/></d:order>"
BY_NAME = "<d:order><d:prop><d:displayname/></d:prop><d:ascending/></d:order>"
GALLERY = (
    "<d:or>"
    + LIKE.format(p="<d:getcontenttype/>", v="image/%")
    + LIKE.format(p="<d:getcontenttype/>", v="video/%")
    + "</d:or>"
)


@pytest.fixture
def tree(target):
    cred = target["users"]["Alice"]
    auth = (cred["login"], cred["app_password"])
    base, login = target["base_url"], cred["login"]
    tag = f"srch-{uuid.uuid4().hex[:6]}"
    root = f"{base}/remote.php/dav/files/{login}/{tag}"
    assert requests.request("MKCOL", root, auth=auth).status_code == 201
    assert requests.request("MKCOL", f"{root}/Pics", auth=auth).status_code == 201
    for name, mtime in (("Photo1.JPG", 1700000000), ("clip.mp4", 1700100000), ("doc.txt", 1700200000)):
        r = requests.put(f"{root}/{name}", data=b"x" * 10, auth=auth, headers={"X-OC-Mtime": str(mtime)})
        assert r.status_code in (201, 204), r.text
    yield {"auth": auth, "base": base, "login": login, "tag": tag, "root": root}
    requests.delete(root, auth=auth)


def _search(t, where, order="", limit=50, select="<d:displayname/><d:getcontenttype/><oc:fileid/>",
            scope=None):
    scope = scope or f"/files/{t['login']}/{t['tag']}"
    body = (
        '<?xml version="1.0"?><d:searchrequest xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns" '
        'xmlns:nc="http://nextcloud.org/ns"><d:basicsearch>'
        f"<d:select><d:prop>{select}</d:prop></d:select>"
        f"<d:from><d:scope><d:href>{scope}</d:href><d:depth>infinity</d:depth></d:scope></d:from>"
        f"<d:where>{where}</d:where><d:orderby>{order}</d:orderby>"
        f"<d:limit><d:nresults>{limit}</d:nresults></d:limit></d:basicsearch></d:searchrequest>"
    )
    return requests.request(
        "SEARCH", f"{t['base']}/remote.php/dav/", data=body, auth=t["auth"],
        headers={"Content-Type": "text/xml"},
    )


def _names(t, r):
    assert r.status_code == 207, r.text
    hrefs = re.findall(r"<d:href>([^<]*)</d:href>", r.text)
    return [h.split(f"/{t['tag']}", 1)[1] for h in hrefs]


def test_media_and_dates(tree):
    t = tree
    assert _names(t, _search(t, GALLERY, BY_MTIME)) == ["/clip.mp4", "/Photo1.JPG"]
    # The Android app pages the media tab with "older than" in Unix seconds;
    # "recently modified" sends an ISO date.
    older = "<d:and>" + CMP.format(op="lt", p="<d:getlastmodified/>", v="1700050000") + GALLERY + "</d:and>"
    assert _names(t, _search(t, older, BY_MTIME)) == ["/Photo1.JPG"]
    newer = CMP.format(op="gt", p="<d:getlastmodified/>", v="2023-11-15T12:00:00Z")
    assert _names(t, _search(t, newer, BY_MTIME)) == ["/Pics/", "/doc.txt", "/clip.mp4"]
    r = _search(t, GALLERY, BY_MTIME, limit=1)
    assert _names(t, r) == ["/clip.mp4"]
    # The selected properties come back as a PROPFIND gives them.
    assert "<d:getcontenttype>video/mp4</d:getcontenttype>" in r.text
    assert re.search(r"<oc:fileid>\d+</oc:fileid>", r.text)


def test_names_collections_and_order(tree):
    t = tree
    every = LIKE.format(p="<d:displayname/>", v="%")
    # The scope folder itself is no result; names sort by byte value.
    assert _names(t, _search(t, every, BY_NAME)) == ["/Photo1.JPG", "/Pics/", "/clip.mp4", "/doc.txt"]
    # like ignores case, eq does not.
    assert _names(t, _search(t, LIKE.format(p="<d:displayname/>", v="%photo%"))) == ["/Photo1.JPG"]
    assert _names(t, _search(t, CMP.format(op="eq", p="<d:displayname/>", v="doc.txt"))) == ["/doc.txt"]
    assert _names(t, _search(t, CMP.format(op="eq", p="<d:displayname/>", v="DOC.txt"))) == []
    assert _names(t, _search(t, "<d:is-collection/>")) == ["/Pics/"]
    assert _names(t, _search(t, "<d:not><d:is-collection/></d:not>", BY_NAME)) == [
        "/Photo1.JPG", "/clip.mp4", "/doc.txt",
    ]
    assert _names(t, _search(t, CMP.format(op="eq", p="<d:getcontenttype/>", v="image/jpeg"))) == ["/Photo1.JPG"]
    # Without orderby: by file id, so in the order they were made.
    assert _names(t, _search(t, every)) == ["/Pics/", "/Photo1.JPG", "/clip.mp4", "/doc.txt"]


def test_favorites_and_file_id(tree):
    t = tree
    url = f"{t['root']}/doc.txt"
    r = requests.request(
        "PROPPATCH", url, auth=t["auth"],
        data='<?xml version="1.0"?><d:propertyupdate xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">'
        "<d:set><d:prop><oc:favorite>1</oc:favorite></d:prop></d:set></d:propertyupdate>",
    )
    assert r.status_code == 207, r.text
    fav = CMP.format(op="eq", p="<oc:favorite/>", v="1")
    assert _names(t, _search(t, fav)) == ["/doc.txt"]
    fid = re.search(r"<oc:fileid>(\d+)</oc:fileid>", _search(t, fav).text).group(1)
    by_id = CMP.format(op="eq", p="<oc:fileid/>", v=fid)
    assert _names(t, _search(t, by_id)) == ["/doc.txt"]


def test_refusals(tree):
    t = tree
    r = _search(t, CMP.format(op="eq", p="<d:foo/>", v="1"))
    assert r.status_code == 400
    assert "not a valid property" in r.text
    # Another account's files are not a folder of the caller's.
    r = _search(t, LIKE.format(p="<d:displayname/>", v="%"), scope="/files/bob")
    assert r.status_code == 500
    assert "Search is only supported on directories" in r.text
