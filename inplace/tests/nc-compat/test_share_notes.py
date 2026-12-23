"""The note on a share: in the share API, and as ``nc:note`` over DAV.

Regression it would catch: Enoiko dropped the note on a share with a person or
group, and told no recipient the note of any share. The mobile clients show it
above the folder. Passes against the Nextcloud 35.0.4 reference, too
(``--target-file .work/nextcloud.json``).
"""

from __future__ import annotations

import re
import uuid

import pytest
import requests

ASK = ('<d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns" '
       'xmlns:nc="http://nextcloud.org/ns"><d:prop><nc:note/><oc:fileid/></d:prop></d:propfind>')
TEXT = "Please read\nand <sign>"


def _session(target, uid):
    cred = target["users"][uid]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    s.headers["OCS-APIRequest"] = "true"
    return s, cred["login"]


def _notes(s, url, depth="0"):
    """path → note, without the items that have none."""
    r = s.request("PROPFIND", url, data=ASK, headers={"Depth": depth})
    assert r.status_code == 207, r.text
    out = {}
    for block in re.findall(r"<d:response>(.*?)</d:response>", r.text, re.S):
        note = re.search(r"<nc:note>([^<]+)</nc:note>", block)
        if note:
            href = re.search(r"<d:href>([^<]*)</d:href>", block).group(1)
            out[href.rstrip("/").rsplit("/", 1)[1]] = note.group(1)
    return out


@pytest.fixture
def folder(target):
    alice, login = _session(target, "Alice")
    name = f"note-{uuid.uuid4().hex[:8]}"
    url = f"{target['base_url']}/remote.php/dav/files/{login}/{name}"
    assert alice.request("MKCOL", url).status_code == 201
    assert alice.put(f"{url}/in.txt", data=b"x").status_code == 201
    yield name, url
    alice.delete(url)


def test_the_note_on_a_share_with_a_person(target, folder):
    name, url = folder
    base = target["base_url"]
    alice, _ = _session(target, "Alice")
    bob, bob_login = _session(target, "bob")
    api = f"{base}/ocs/v2.php/apps/files_sharing/api/v1/shares"
    json = {"format": "json"}

    r = alice.post(api, params=json, data={
        "path": f"/{name}", "shareType": 0, "shareWith": bob_login, "permissions": 31, "note": TEXT})
    assert r.status_code == 200, r.text
    share = r.json()["ocs"]["data"]
    assert share["note"] == TEXT

    def listed(s, **params):
        r = s.get(api, params={**json, **params})
        return next(x["note"] for x in r.json()["ocs"]["data"] if x["id"] == share["id"])

    assert listed(alice) == TEXT
    assert listed(bob, shared_with_me="true") == TEXT

    there = f"{base}/remote.php/dav/files/{bob_login}/{name}"
    shown = TEXT.replace("<", "&lt;").replace(">", "&gt;")
    # On the shared item and on what is inside it, for the recipient only.
    assert _notes(bob, there, "1") == {name: shown, "in.txt": shown}
    assert _notes(bob, f"{base}/remote.php/dav/files/{bob_login}/", "1")[name] == shown
    assert _notes(alice, url, "1") == {}

    def update(s, **data):
        r = s.put(f"{api}/{share['id']}", params=json, data=data)
        return r.status_code, r.json()["ocs"]["data"]

    # Changing something else leaves it, also when that changes the role.
    status, now = update(alice, permissions=1)
    assert (status, now["note"]) == (200, TEXT)
    assert update(bob, note="mine")[0] == 403
    status, now = update(alice, note="")
    assert (status, now["note"]) == (200, "")
    assert _notes(bob, there) == {}


def test_the_note_on_a_link(target, folder):
    name, _ = folder
    base = target["base_url"]
    alice, _ = _session(target, "Alice")
    r = alice.post(f"{base}/ocs/v2.php/apps/files_sharing/api/v1/shares", params={"format": "json"},
                   data={"path": f"/{name}", "shareType": 3, "note": "Hello & welcome"})
    assert r.status_code == 200, r.text
    token = r.json()["ocs"]["data"]["token"]
    got = _notes(requests.Session(), f"{base}/public.php/dav/files/{token}/", "1")
    assert got == {token: "Hello &amp; welcome", "in.txt": "Hello &amp; welcome"}
