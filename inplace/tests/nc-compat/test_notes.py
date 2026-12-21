"""The Notes app API v1 round trip: create, list, fetch, edit, rename, delete.

The differential scenarios only read (an empty list and the settings), so
this pins the writes the Notes apps make. Regression it caught: Enoiko had
no Notes API at all, and every Notes client answered "Notes app not
installed". A note must also stay a plain file, so the round trip checks
it over WebDAV too.

Runs as Alice: the differential ``notes.list`` scenario pins bob's empty
list, so bob's notes folder is left alone.
"""

from __future__ import annotations

import requests

UID = "Alice"
API = "/index.php/apps/notes/api/v1"


def _session(target):
    cred = target["users"][UID]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    s.headers["Accept"] = "application/json"
    return target["base_url"], s


def test_notes_round_trip(target):
    base, s = _session(target)
    files = f"{base}/remote.php/dav/files/{UID}"

    r = s.post(f"{base}{API}/notes", json={"title": "Pin: shopping/list?", "category": "Pin/Sub",
                                           "content": "milk\neggs", "modified": 1700000000})
    assert r.status_code == 200, r.text
    note = r.json()
    nid = note["id"]
    try:
        # Characters a file name cannot hold are dropped; the category is a folder.
        assert note["title"] == "Pin shoppinglist"
        assert note["category"] == "Pin/Sub"
        assert note["content"] == "milk\neggs"
        assert note["modified"] == 1700000000
        assert note["favorite"] is False and note["readonly"] is False
        assert isinstance(nid, int) and len(note["etag"]) == 32

        # The note is a plain file.
        r = s.get(f"{files}/Notes/Pin/Sub/Pin shoppinglist.md")
        assert r.status_code == 200 and r.text == "milk\neggs"

        # Listed, and `exclude` drops fields but never the id.
        listed = s.get(f"{base}{API}/notes", params={"exclude": "content,etag"}).json()
        mine = [n for n in listed if n["id"] == nid]
        assert mine and "content" not in mine[0] and "etag" not in mine[0]
        assert mine[0]["title"] == "Pin shoppinglist"

        # pruneBefore: an unchanged note comes back as its id only.
        pruned = s.get(f"{base}{API}/notes", params={"pruneBefore": 1800000000}).json()
        assert {"id": nid} in pruned

        # A stale If-Match is refused, so a client never overwrites an edit
        # it has not seen.
        r = s.put(f"{base}{API}/notes/{nid}", json={"content": "lost"},
                  headers={"If-Match": '"0000"'})
        assert r.status_code == 412
        assert s.get(f"{base}{API}/notes/{nid}").json()["content"] == "milk\neggs"

        # Edit, rename, recategorise and favourite in one PUT.
        r = s.put(f"{base}{API}/notes/{nid}", json={
            "content": "milk\neggs\nbread", "title": "Groceries", "category": "",
            "favorite": True}, headers={"If-Match": f'"{note["etag"]}"'})
        assert r.status_code == 200, r.text
        edited = r.json()
        assert edited["id"] == nid
        assert (edited["title"], edited["category"], edited["favorite"]) == ("Groceries", "", True)
        assert edited["etag"] != note["etag"]
        assert s.get(f"{files}/Notes/Groceries.md").text == "milk\neggs\nbread"
        assert s.get(f"{files}/Notes/Pin/Sub/Pin shoppinglist.md").status_code == 404

        # A second note with the same title is numbered, as Nextcloud does.
        r = s.post(f"{base}{API}/notes", json={"title": "Groceries", "content": "x"})
        assert r.json()["title"] == "Groceries (2)"
        assert s.delete(f"{base}{API}/notes/{r.json()['id']}").status_code == 200
    finally:
        assert s.delete(f"{base}{API}/notes/{nid}").status_code == 200
        s.request("DELETE", f"{files}/Notes/Pin")

    assert s.get(f"{base}{API}/notes/{nid}").status_code == 404


def test_notes_settings_round_trip(target):
    base, s = _session(target)
    before = s.get(f"{base}{API}/settings").json()
    try:
        r = s.put(f"{base}{API}/settings", json={"fileSuffix": ".txt"})
        assert r.status_code == 200 and r.json()["fileSuffix"] == ".txt"
        assert s.get(f"{base}{API}/settings").json()["fileSuffix"] == ".txt"
        assert s.put(f"{base}{API}/settings", json={"notesPath": "../"}).status_code == 400
    finally:
        s.put(f"{base}{API}/settings", json=before)
