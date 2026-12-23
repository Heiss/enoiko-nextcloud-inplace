"""Incoming shares appear in the recipient's tree, as in Nextcloud.

Regression it caught: upstream left items shared with a user out of that
user's Nextcloud tree. A real desktop client moved over from Nextcloud then
deleted its local copies of every shared folder. Measured on the 35.0.4
reference and passing against both sides (``--target-file
.work/nextcloud.json`` runs it against the reference).

The most important assertion is the last one: removing the mount from the
recipient's tree never touches the owner's data.
"""

from __future__ import annotations

import re
import time
import urllib.parse
import uuid

import requests

PROPS = ('<?xml version="1.0"?><d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns" '
         'xmlns:nc="http://nextcloud.org/ns"><d:prop><oc:permissions/><nc:mount-type/>'
         "<oc:owner-id/><nc:is-mount-root/><d:resourcetype/></d:prop></d:propfind>")
OCS = {"OCS-APIRequest": "true"}


def _session(target, uid):
    cred = target["users"][uid]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    return s, cred["login"]


def _token(target, uid):
    base = target["base_url"]
    r = requests.post(f"{base}/api/auth/login", json={
        "username": target["users"][uid]["login"], "password": target["users"][uid]["password"]})
    assert r.status_code == 200, r.text
    return {"Authorization": f"Bearer {r.json()['access_token']}"}


def _share(target, owner, recipient, name, editor=True):
    """Share the owner's root folder ``name`` with ``recipient`` (editor, or
    viewer with ``editor=False``).

    Over OCS on the reference. On Enoiko an app password may not write
    shares (``sharing`` is read-only for app passwords, a decision still
    open), so the same grant is made through the REST API a browser uses.
    """
    base = target["base_url"]
    if target.get("target") != "enoiko":
        s, _ = _session(target, owner)
        r = s.post(f"{base}/ocs/v2.php/apps/files_sharing/api/v1/shares?format=json",
                   headers=OCS, data={"path": f"/{name}", "shareType": 0,
                                      "shareWith": target["users"][recipient]["login"],
                                      "permissions": 31 if editor else 1})
        assert r.status_code == 200, r.text
        return
    h = _token(target, owner)
    home = requests.get(f"{base}/api/folders", headers=h).json()[0]["id"]
    items = requests.get(f"{base}/api/folders/{home}/resources", headers=h).json()["items"]
    folder = next(i["resource"]["id"] for i in items
                  if i["resource_type"] == "folder" and i["resource"]["name"] == name)
    who = requests.get(f"{base}/api/auth/me", headers=_token(target, recipient)).json()["full"]["user"]["id"]
    r = requests.post(f"{base}/api/grants", headers=h, json={
        "subject": {"type": "user", "id": who},
        "resource": {"type": "folder", "id": folder},
        "role": "editor" if editor else "viewer"})
    assert r.status_code in (200, 201), r.text


def _responses(text):
    """href (decoded, without the files prefix) → response XML."""
    out = {}
    for r in re.findall(r"<d:response>(.*?)</d:response>", text, re.S):
        href = urllib.parse.unquote(re.search(r"<d:href>([^<]*)</d:href>", r).group(1))
        out[href.split("/remote.php/dav/files/", 1)[1].split("/", 1)[1]] = r
    return out


def _value(resp, prop):
    m = re.search(rf"<{prop}>([^<]*)</{prop}>", resp)
    return m.group(1) if m else None


def test_incoming_share_is_mounted(target):
    base = target["base_url"]
    bob, bob_login = _session(target, "bob")
    alice, alice_login = _session(target, "Alice")
    name = f"pin-mount-{uuid.uuid4().hex[:6]}"
    bf = f"{base}/remote.php/dav/files/{bob_login}/{name}"
    af = f"{base}/remote.php/dav/files/{alice_login}"
    try:
        assert bob.request("MKCOL", bf).status_code == 201
        assert bob.put(f"{bf}/in.txt", data=b"owner data").status_code in (201, 204)
        # Alice already has an item of that name: the mount becomes "name (2)".
        assert alice.request("MKCOL", f"{af}/{name}").status_code == 201
        _share(target, "bob", "Alice", name)
        mount = f"{name} (2)"
        mq = urllib.parse.quote(mount)

        root = alice.request("PROPFIND", f"{af}/", data=PROPS, headers={"Depth": "1"})
        assert root.status_code == 207
        entries = _responses(root.text)
        assert f"{mount}/" in entries, sorted(entries)
        e = entries[f"{mount}/"]
        assert _value(e, "nc:mount-type") == "shared"
        assert _value(e, "nc:is-mount-root") == "true"
        assert _value(e, "oc:owner-id") == bob_login
        assert _value(e, "oc:permissions").startswith("S")
        assert _value(entries[f"{name}/"], "nc:mount-type") == ""

        # A change inside the share changes the recipient's root ETag, or the
        # desktop client never looks inside again.
        def root_etag():
            r = alice.request("PROPFIND", f"{af}/", headers={"Depth": "0"},
                              data='<d:propfind xmlns:d="DAV:"><d:prop><d:getetag/></d:prop></d:propfind>')
            return re.search(r"<d:getetag>([^<]*)</d:getetag>", r.text).group(1)
        # Enoiko's folder ETags settle asynchronously after the writes above
        # (upstream's tree-ETag queue); wait until it holds still.
        before, deadline = root_etag(), time.monotonic() + 15
        while time.monotonic() < deadline:
            time.sleep(1)
            now = root_etag()
            if now == before:
                break
            before = now
        assert root_etag() == before, "the root ETag must be stable while nothing changes"
        assert bob.put(f"{bf}/by-owner.txt", data=b"x").status_code in (201, 204)
        # Enoiko bumps folder ETags asynchronously (upstream's tree-ETag
        # queue), within a second or two; Nextcloud does it at once.
        deadline = time.monotonic() + 15
        while root_etag() == before and time.monotonic() < deadline:
            time.sleep(0.25)
        assert root_etag() != before

        # Inside the mount: reads and writes reach the owner's folder.
        assert alice.get(f"{af}/{mq}/in.txt").content == b"owner data"
        assert alice.put(f"{af}/{mq}/new.txt", data=b"from alice").status_code == 201
        assert bob.get(f"{bf}/new.txt").content == b"from alice"
        inside = _responses(alice.request("PROPFIND", f"{af}/{mq}/", data=PROPS,
                                          headers={"Depth": "1"}).text)
        assert {f"{mount}/", f"{mount}/in.txt", f"{mount}/new.txt",
                f"{mount}/by-owner.txt"} <= set(inside), sorted(inside)
        assert _value(inside[f"{mount}/in.txt"], "oc:owner-id") == bob_login
        assert _value(inside[f"{mount}/in.txt"], "nc:is-mount-root") == "false"

        # Moving the mount changes only Alice's view.
        assert alice.request("MKCOL", f"{af}/{name}-work").status_code == 201
        moved = f"{af}/{name}-work/Shared"
        r = alice.request("MOVE", f"{af}/{mq}", headers={"Destination": moved})
        assert r.status_code == 201, r.text
        assert alice.get(f"{moved}/in.txt").content == b"owner data"
        assert bob.request("PROPFIND", bf, headers={"Depth": "0"}).status_code == 207

        # Removing the mount from Alice's tree leaves the owner's data alone.
        assert alice.delete(moved).status_code == 204
        assert alice.request("PROPFIND", moved, headers={"Depth": "0"}).status_code == 404
        assert bob.get(f"{bf}/in.txt").content == b"owner data"
        assert bob.get(f"{bf}/new.txt").content == b"from alice"
    finally:
        bob.request("DELETE", bf)
        alice.request("DELETE", f"{af}/{name}")
        alice.request("DELETE", f"{af}/{name}-work")


def _group_with(target, members, gid=None):
    """Create a group holding ``members`` as the admin; returns (subject, cleanup)."""
    base = target["base_url"]
    gid = gid or f"pin-group-{uuid.uuid4().hex[:6]}"
    if target.get("target") != "enoiko":
        # Nextcloud refuses user administration over an app password.
        admin = requests.Session()
        admin.auth = (target["users"]["admin"]["login"], target["users"]["admin"]["password"])
        ocs = f"{base}/ocs/v2.php/cloud"
        assert admin.post(f"{ocs}/groups?format=json", headers=OCS,
                          data={"groupid": gid}).status_code == 200
        for uid in members:
            r = admin.post(f"{ocs}/users/{target['users'][uid]['login']}/groups?format=json",
                           headers=OCS, data={"groupid": gid})
            assert r.status_code == 200, r.text
        return gid, lambda: admin.delete(f"{ocs}/groups/{gid}?format=json", headers=OCS)
    h = _token(target, "admin")
    r = requests.post(f"{base}/api/groups", headers=h, json={"name": gid})
    assert r.status_code in (200, 201), r.text
    group = r.json()["id"]
    for uid in members:
        who = requests.get(f"{base}/api/auth/me", headers=_token(target, uid)).json()["full"]["user"]["id"]
        r = requests.post(f"{base}/api/groups/{group}/members", headers=h, json={"user_id": who})
        assert r.status_code in (200, 201, 204), r.text
    # The group's name is its Nextcloud group id.
    return gid, lambda: requests.delete(f"{base}/api/groups/{group}", headers=h)


def _share_with_group(target, owner, group, name, permissions=1):
    s, _ = _session(target, owner)
    r = s.post(f"{target['base_url']}/ocs/v2.php/apps/files_sharing/api/v1/shares?format=json",
               headers=OCS, data={"path": f"/{name}", "shareType": 1,
                                  "shareWith": group, "permissions": permissions})
    assert r.status_code == 200, r.text
    return r.json()["ocs"]["data"]


def test_group_share_over_the_share_api(target):
    """A share with a group is made, listed, changed and removed over OCS.

    Regression it would catch: ``POST shares`` refused ``shareType=1`` with
    400, so typing a group into the apps' share sheet failed although
    Enoiko can share with groups. Measured on the reference: an unknown
    group is 404 "Please specify a valid group"; the share lists as type 1
    with the group id as recipient.
    """
    base = target["base_url"]
    bob, bob_login = _session(target, "bob")
    api = f"{base}/ocs/v2.php/apps/files_sharing/api/v1/shares"
    name = f"pin-gshare-{uuid.uuid4().hex[:6]}"
    bf = f"{base}/remote.php/dav/files/{bob_login}/{name}"
    group, drop_group = _group_with(target, ["Alice"])
    try:
        assert bob.request("MKCOL", bf).status_code == 201
        r = bob.post(f"{api}?format=json", headers=OCS, data={
            "path": f"/{name}", "shareType": 1, "shareWith": f"no-such-{group}"})
        assert r.status_code == 404
        assert r.json()["ocs"]["meta"]["message"] == "Please specify a valid group"

        # The share sheet finds the group by its name (test_sharees.py).
        r = bob.get(f"{base}/ocs/v2.php/apps/files_sharing/api/v1/sharees", headers=OCS,
                    params={"format": "json", "search": group, "itemType": "folder"})
        assert {"shareType": 1, "shareWith": group} in [
            g["value"] for g in r.json()["ocs"]["data"]["exact"]["groups"]]

        d = _share_with_group(target, "bob", group, name, permissions=1)
        assert (d["share_type"], d["share_with"], d["share_with_displayname"]) == (1, group, group)
        assert d["permissions"] == 1 and d["token"] is None and d["path"] == f"/{name}"

        r = bob.get(f"{api}?format=json&path=/{name}", headers=OCS)
        listed = [x for x in r.json()["ocs"]["data"] if x["id"] == d["id"]]
        assert len(listed) == 1 and listed[0]["share_type"] == 1

        r = bob.put(f"{api}/{d['id']}?format=json", headers=OCS, data={"permissions": 31})
        assert r.status_code == 200, r.text
        assert r.json()["ocs"]["data"]["permissions"] & 2

        assert bob.delete(f"{api}/{d['id']}?format=json", headers=OCS).status_code == 200
        r = bob.get(f"{api}?format=json&path=/{name}", headers=OCS)
        assert not [x for x in r.json()["ocs"]["data"] if x["id"] == d["id"]]
    finally:
        bob.request("DELETE", bf)
        drop_group()


def test_group_share_is_mounted_for_each_member(target):
    """A share with a group is mounted for its members, read-only here.

    Regression it would catch: mounts read only user grants, so a folder
    shared with a group vanished from every member's tree after the move,
    and their desktop clients deleted the local copies.
    """
    base = target["base_url"]
    bob, bob_login = _session(target, "bob")
    alice, alice_login = _session(target, "Alice")
    name = f"pin-gmount-{uuid.uuid4().hex[:6]}"
    bf = f"{base}/remote.php/dav/files/{bob_login}/{name}"
    af = f"{base}/remote.php/dav/files/{alice_login}"
    group, drop_group = _group_with(target, ["Alice"])
    try:
        assert bob.request("MKCOL", bf).status_code == 201
        assert bob.put(f"{bf}/in.txt", data=b"group data").status_code in (201, 204)
        _share_with_group(target, "bob", group, name)

        entries = _responses(alice.request("PROPFIND", f"{af}/", data=PROPS,
                                           headers={"Depth": "1"}).text)
        assert f"{name}/" in entries, sorted(entries)
        e = entries[f"{name}/"]
        assert _value(e, "nc:mount-type") == "shared"
        assert _value(e, "oc:owner-id") == bob_login
        assert "W" not in _value(e, "oc:permissions") and "C" not in _value(e, "oc:permissions")
        assert alice.get(f"{af}/{name}/in.txt").content == b"group data"
        assert alice.put(f"{af}/{name}/nope.txt", data=b"x").status_code in (403, 404)

        # One member removing it from their tree is their view only.
        assert alice.delete(f"{af}/{name}").status_code == 204
        assert alice.request("PROPFIND", f"{af}/{name}", headers={"Depth": "0"}).status_code == 404
        assert bob.get(f"{bf}/in.txt").content == b"group data"
    finally:
        bob.request("DELETE", bf)
        drop_group()


def test_move_and_copy_across_a_share_boundary(target):
    """MOVE and COPY between the recipient's own tree and a mounted share.

    Regression it would catch: the first mount steps answered 403 to every
    transfer that crossed a mount's boundary, so a desktop client that moved
    a file into a shared folder (or out of it) failed the sync and kept
    retrying. Measured on the reference: into and out of an editable share
    works and the item belongs to the owner afterwards; a read-only share
    refuses anything that would change it, but copying out of it works.
    """
    base = target["base_url"]
    alice, alice_login = _session(target, "Alice")
    bob, bob_login = _session(target, "bob")
    tag = uuid.uuid4().hex[:6]
    rw, ro = f"xrw{tag}", f"xro{tag}"
    for name, editor in ((rw, True), (ro, False)):
        assert alice.request("MKCOL", f"{base}/remote.php/dav/files/{alice_login}/{name}").status_code == 201
        alice.put(f"{base}/remote.php/dav/files/{alice_login}/{name}/inner.txt", data=b"inner")
        _share(target, "Alice", "bob", name, editor=editor)

    def url(path):
        return f"{base}/remote.php/dav/files/{bob_login}/{path}"

    def transfer(method, src, dst, **headers):
        return bob.request(method, url(src), headers={"Destination": url(dst), **headers})

    def alice_has(path):
        r = alice.request("PROPFIND", f"{base}/remote.php/dav/files/{alice_login}/{path}",
                          headers={"Depth": "0"}, data=PROPS)
        return r.status_code == 207

    bob.put(url(f"own{tag}.txt"), data=b"own")
    assert bob.request("MKCOL", url(f"ownd{tag}")).status_code == 201
    bob.put(url(f"ownd{tag}/a.txt"), data=b"a")
    bob.put(url(f"c{tag}.txt"), data=b"c")

    # Into the editable share: the owner sees the items, under the new names.
    r = transfer("MOVE", f"own{tag}.txt", f"{rw}/moved.txt")
    assert r.status_code == 201, r.text
    assert r.headers.get("etag")
    assert transfer("MOVE", f"ownd{tag}", f"{rw}/movedd").status_code == 201
    assert transfer("COPY", f"c{tag}.txt", f"{rw}/c.txt").status_code == 201
    assert alice_has(f"{rw}/moved.txt") and alice_has(f"{rw}/movedd/a.txt") and alice_has(f"{rw}/c.txt")
    assert bob.get(url(f"own{tag}.txt")).status_code == 404
    assert bob.get(url(f"c{tag}.txt")).status_code == 200
    # Overwrite: F onto an existing item is a precondition failure.
    assert transfer("COPY", f"c{tag}.txt", f"{rw}/c.txt", Overwrite="F").status_code == 412
    # The moved file now belongs to the share's owner.
    r = alice.request("PROPFIND", f"{base}/remote.php/dav/files/{alice_login}/{rw}/moved.txt",
                      headers={"Depth": "0"}, data=PROPS)
    assert _value(r.text, "oc:owner-id") == target["users"]["Alice"]["login"], r.text

    # Out of it again.
    assert transfer("COPY", f"{rw}/inner.txt", f"copied{tag}.txt").status_code == 201
    assert transfer("MOVE", f"{rw}/inner.txt", f"out{tag}.txt").status_code == 201
    assert bob.get(url(f"out{tag}.txt")).content == b"inner"
    assert not alice_has(f"{rw}/inner.txt")

    # A read-only share: nothing that changes it, but a copy out is fine.
    bob.put(url(f"r{tag}.txt"), data=b"r")
    assert transfer("MOVE", f"r{tag}.txt", f"{ro}/r.txt").status_code == 403
    assert transfer("COPY", f"r{tag}.txt", f"{ro}/r.txt").status_code == 403
    assert transfer("MOVE", f"{ro}/inner.txt", f"r_out{tag}.txt").status_code == 403
    assert transfer("COPY", f"{ro}/inner.txt", f"r_copy{tag}.txt").status_code == 201
    assert alice_has(f"{ro}/inner.txt") and not alice_has(f"{ro}/r.txt")
    assert bob.get(url(f"r{tag}.txt")).status_code == 200


def test_chunked_upload_into_a_share(target):
    """A chunked upload (v2) whose final MOVE lands inside a mounted share.

    Regression it would catch: the assembly wrote to the recipient's own
    tree, where the share's path does not exist, so every large file a
    desktop client uploaded into a shared folder failed (the client uploads
    anything above its chunk size this way). Into a read-only share it is
    refused, as on the reference.
    """
    base = target["base_url"]
    alice, alice_login = _session(target, "Alice")
    bob, bob_login = _session(target, "bob")
    tag = uuid.uuid4().hex[:6]
    rw, ro = f"crw{tag}", f"cro{tag}"
    for name, editor in ((rw, True), (ro, False)):
        assert alice.request("MKCOL", f"{base}/remote.php/dav/files/{alice_login}/{name}").status_code == 201
        _share(target, "Alice", "bob", name, editor=editor)

    def upload(folder):
        dest = f"{base}/remote.php/dav/files/{bob_login}/{folder}/big.bin"
        up = f"{base}/remote.php/dav/uploads/{bob_login}/web-{uuid.uuid4().hex}"
        h = {"Destination": dest}
        assert bob.request("MKCOL", up, headers=h).status_code == 201
        for i, part in enumerate((b"a" * 1000, b"b" * 500), start=1):
            r = bob.put(f"{up}/{i:05d}", data=part, headers={**h, "OC-Total-Length": "1500"})
            assert r.status_code in (201, 204), r.text
        return bob.request("MOVE", f"{up}/.file", headers={**h, "OC-Total-Length": "1500"})

    r = upload(rw)
    assert r.status_code in (201, 204), r.text
    got = alice.get(f"{base}/remote.php/dav/files/{alice_login}/{rw}/big.bin")
    assert got.status_code == 200 and got.content == b"a" * 1000 + b"b" * 500

    r = upload(ro)
    assert r.status_code == 403, r.text
    assert alice.get(f"{base}/remote.php/dav/files/{alice_login}/{ro}/big.bin").status_code == 404


def test_shared_with_me_lists_mounts(target):
    """`GET shares?shared_with_me=true` lists the caller's incoming shares.

    Regression it would catch: the OCS share API answered an empty list, so
    the Files app's "Shared with you" view and the desktop client's share
    overview were empty after the move although the shares were mounted.
    Each entry sits at the recipient's mount target and names the sharer.
    """
    base = target["base_url"]
    alice, alice_login = _session(target, "Alice")
    bob, _ = _session(target, "bob")
    name = f"swm{uuid.uuid4().hex[:6]}"
    assert alice.request("MKCOL", f"{base}/remote.php/dav/files/{alice_login}/{name}").status_code == 201
    _share(target, "Alice", "bob", name)
    url = f"{base}/ocs/v2.php/apps/files_sharing/api/v1/shares?format=json&shared_with_me=true"
    r = bob.get(url, headers=OCS)
    assert r.status_code == 200, r.text
    mine = [s for s in r.json()["ocs"]["data"] if s["file_target"] == f"/{name}"]
    assert len(mine) == 1, r.text
    s = mine[0]
    alice_uid = target["users"]["Alice"]["login"]
    assert (s["share_type"], s["item_type"], s["path"]) == (0, "folder", f"/{name}")
    assert (s["uid_owner"], s["uid_file_owner"]) == (alice_uid, alice_uid)
    assert s["share_with"] == target["users"]["bob"]["login"]
    assert (s["is-mount-root"], s["mount-type"]) == (True, "shared")
    assert s["storage_id"] == f"shared::/{name}"
    assert (s["can_edit"], s["can_delete"]) == (False, True)
    # Read, update, create, delete; Nextcloud adds share (16) when resharing is on.
    assert s["permissions"] & 15 == 15
    for key in ("id", "stime", "item_source", "file_source", "file_parent", "mimetype",
                "displayname_owner", "share_with_displayname", "item_mtime", "token"):
        assert key in s, key
    # The owner's own list does not show it as incoming.
    r = alice.get(url, headers=OCS)
    assert all(x["file_target"] != f"/{name}" for x in r.json()["ocs"]["data"])
    r = bob.get(url + f"&path=/{name}", headers=OCS)
    assert [x["file_target"] for x in r.json()["ocs"]["data"]] == [f"/{name}"]


def test_a_share_taken_out_of_the_tree_can_come_back(target):
    """Nextcloud keeps only group shares for this; a share with a person
    ends when that person removes it. Here both can come back, because the
    owner's share stays in place (decision nc-share-mounts)."""
    base = target["base_url"]
    api = f"{base}/ocs/v2.php/apps/files_sharing/api/v1"
    alice, alice_uid = _session(target, "Alice")
    bob, bob_uid = _session(target, "bob")
    h = {**OCS, "Accept": "application/json"}
    name = f"back-{uuid.uuid4().hex[:8]}"
    assert alice.request("MKCOL", f"{base}/remote.php/dav/files/{alice_uid}/{name}").status_code == 201
    try:
        _share(target, "Alice", "bob", name)
        mount = f"{base}/remote.php/dav/files/{bob_uid}/{name}"
        assert bob.request("PROPFIND", mount, headers={"Depth": "0"}).status_code == 207
        assert bob.delete(mount).status_code == 204
        listed = [s for s in bob.get(f"{api}/deletedshares", headers=h).json()["ocs"]["data"]
                  if s["file_target"] == f"/{name}"]
        assert bob.get(f"{api}/shares/pending", headers=h).json()["ocs"]["data"] == []
        assert bob.post(f"{api}/deletedshares/999999", headers=h).status_code == 404
        if target.get("target") != "enoiko":
            assert listed == []
            return
        assert len(listed) == 1 and listed[0]["id"].startswith("ocinternal:")
        assert listed[0]["permissions"] == 0
        restore = f"{api}/deletedshares/{listed[0]['id']}"
        # Only the recipient's own: the owner cannot name it.
        assert alice.post(restore, headers=h).status_code == 404
        assert bob.post(restore, headers=h).status_code == 200
        assert bob.request("PROPFIND", mount, headers={"Depth": "0"}).status_code == 207
        assert bob.post(restore, headers=h).status_code == 404
    finally:
        alice.delete(f"{base}/remote.php/dav/files/{alice_uid}/{name}")
