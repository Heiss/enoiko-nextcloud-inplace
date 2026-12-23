"""File properties the clients ask for and the reference answers
(decision ``nc-asked-props.md``).

Regression it would catch: upstream left ``d:supportedlock``,
``nc:reminder-due-date``, ``nc:share-attributes``, ``nc:is-federated`` and
``oc:tags`` out of its answer, and OPTIONS without ``MS-Author-Via``, so a
client asking for them read "absent" (no lock support, no reminder) where
Nextcloud answers a value. Pinned on both targets.
"""

from __future__ import annotations

import re
import uuid

import requests

PROPFIND = (
    '<d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns" xmlns:nc="http://nextcloud.org/ns">'
    "<d:prop><oc:fileid/><d:supportedlock/><nc:reminder-due-date/><nc:share-attributes/>"
    "<nc:is-federated/><oc:tags/></d:prop></d:propfind>"
)


def _session(target):
    u = target["users"]["Alice"]
    s = requests.Session()
    s.auth = (u["login"], u["app_password"])
    s.headers["OCS-APIRequest"] = "true"
    return s, u["login"]


def _ok_props(text):
    """The 200 propstat's properties, whitespace removed."""
    text = re.sub(r">\s+<", "><", text)
    for ps in re.findall(r"<d:propstat>(.*?)</d:propstat>", text, re.S):
        if "404" not in ps:
            return ps
    return ""


def test_props_the_clients_ask_for(target):
    s, uid = _session(target)
    dav = f"{target['base_url']}/remote.php/dav/files/{uid}"
    name = f"asked-{uuid.uuid4().hex[:8]}.txt"
    assert s.put(f"{dav}/{name}", data=b"x").status_code in (201, 204)
    try:
        for path in (f"/{name}", "/"):
            r = s.request("PROPFIND", dav + path, data=PROPFIND, headers={"Depth": "0"})
            ok = _ok_props(r.text)
            assert "<d:lockentry><d:lockscope><d:exclusive/></d:lockscope>" in ok, ok
            assert "<d:lockscope><d:shared/></d:lockscope>" in ok, ok
            assert "<nc:share-attributes>[]</nc:share-attributes>" in ok, ok
            assert re.search(r"<nc:is-federated(/>|></nc:is-federated>)", ok), ok
            assert "<oc:tags/>" in ok or "<oc:tags></oc:tags>" in ok, ok
            assert re.search(r"<nc:reminder-due-date(/>|></nc:reminder-due-date>)", ok), ok

        r = s.request("PROPFIND", f"{dav}/{name}", data=PROPFIND, headers={"Depth": "0"})
        fid = re.search(r"<oc:fileid>(\d+)<", r.text).group(1)
        due = "2031-03-04T05:06:07+00:00"
        r = s.put(
            f"{target['base_url']}/ocs/v2.php/apps/files_reminders/api/v1/{fid}?format=json",
            json={"dueDate": due},
        )
        assert r.json()["ocs"]["meta"]["statuscode"] == 201, r.text
        r = s.request("PROPFIND", f"{dav}/{name}", data=PROPFIND, headers={"Depth": "0"})
        assert f"<nc:reminder-due-date>{due}</nc:reminder-due-date>" in _ok_props(r.text)
    finally:
        s.delete(f"{dav}/{name}")


def test_options_names_the_authoring_protocol(target):
    s, uid = _session(target)
    r = s.options(f"{target['base_url']}/remote.php/dav/files/{uid}/")
    assert r.status_code == 200
    assert r.headers.get("MS-Author-Via") == "DAV"
