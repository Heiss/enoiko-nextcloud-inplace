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


def _share(target, owner, recipient, name):
    """Share the owner's root folder ``name`` with ``recipient`` as editor.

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
                                      "permissions": 31})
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
        "resource": {"type": "folder", "id": folder}, "role": "editor"})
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
        # The bumps from the setup above, and from the test before this one,
        # are asynchronous too (see below). One landing between two reads
        # failed this in CI, so wait until none has for three seconds.
        before, since = root_etag(), time.monotonic()
        deadline = since + 30
        while time.monotonic() - since < 3:
            assert time.monotonic() < deadline, "the root ETag must be stable while nothing changes"
            time.sleep(0.25)
            if (now := root_etag()) != before:
                before, since = now, time.monotonic()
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
