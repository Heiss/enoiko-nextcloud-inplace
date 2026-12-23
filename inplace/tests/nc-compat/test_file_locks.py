"""Files can be locked like with Nextcloud's files_lock app.

The desktop client's "Lock file" action and the Office integrations send
``LOCK``/``UNLOCK`` with ``X-User-Lock: 1`` and read ``nc:lock*`` in
PROPFIND to show a locked file read-only. Regression it would catch: the
header was ignored, so a lock never stopped anyone else's edit, and a
client showed no lock at all (decision ``nc-files-lock.md``). Runs
against the reference too.
"""

from __future__ import annotations

import uuid

import requests

from test_share_mounts import _share

OCS = {"OCS-APIRequest": "true"}
USER_LOCK = {"X-User-Lock": "1"}
PROPS = """<?xml version="1.0"?>
<d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns" xmlns:nc="http://nextcloud.org/ns">
 <d:prop><oc:fileid/><nc:lock/><nc:lock-owner/><nc:lock-owner-type/><nc:lock-time/>
 <nc:lock-timeout/><nc:lock-token/></d:prop>
</d:propfind>"""


def _session(target, uid):
    cred = target["users"][uid]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    return s


def _prop(text, name):
    import re

    m = re.search(rf"<nc:{name}>([^<]*)</nc:{name}>", text)
    return m.group(1) if m else None


def test_user_lock_keeps_others_out(target):
    base = target["base_url"]
    bob, alice = _session(target, "bob"), _session(target, "Alice")
    alice_uid = target["users"]["Alice"]["login"]
    d = f"lockdir-{uuid.uuid4().hex[:8]}"
    bob_dav = f"{base}/remote.php/dav/files/bob/{d}"
    assert bob.request("MKCOL", bob_dav).status_code == 201
    assert bob.put(f"{bob_dav}/doc.txt", data=b"one").status_code == 201
    _share(target, "bob", "Alice", d)
    alice_file = f"{base}/remote.php/dav/files/{alice_uid}/{d}/doc.txt"
    assert alice.request("PROPFIND", alice_file, headers={"Depth": "0"}).status_code == 207

    r = bob.request("LOCK", f"{bob_dav}/doc.txt", headers=USER_LOCK)
    assert r.status_code == 200, r.text
    assert _prop(r.text, "lock") == "1"
    assert _prop(r.text, "lock-owner") == "bob"
    assert _prop(r.text, "lock-owner-type") == "0"
    assert _prop(r.text, "lock-timeout") == "0"
    assert (_prop(r.text, "lock-token") or "").startswith("files_lock/")
    # Locking again as the owner is fine.
    assert bob.request("LOCK", f"{bob_dav}/doc.txt", headers=USER_LOCK).status_code == 200

    p = bob.request("PROPFIND", f"{bob_dav}/doc.txt", headers={"Depth": "0"}, data=PROPS)
    assert _prop(p.text, "lock") == "1" and _prop(p.text, "lock-owner") == "bob"

    # Someone else cannot change it, or lock or unlock it.
    r = alice.put(alice_file, data=b"two")
    assert r.status_code == 423, r.text
    assert "Sabre\\DAV\\Exception\\Locked" in r.text
    assert alice.request("DELETE", alice_file).status_code == 423
    moved = f"{base}/remote.php/dav/files/{alice_uid}/{d}/moved.txt"
    assert alice.request("MOVE", alice_file, headers={"Destination": moved}).status_code == 423
    assert alice.request("LOCK", alice_file, headers=USER_LOCK).status_code == 423
    assert alice.request("UNLOCK", alice_file, headers=USER_LOCK).status_code == 423
    # The owner of the lock writes as usual.
    assert bob.put(f"{bob_dav}/doc.txt", data=b"mine").status_code == 204

    r = bob.request("UNLOCK", f"{bob_dav}/doc.txt", headers=USER_LOCK)
    assert r.status_code == 200 and _prop(r.text, "lock") == ""
    assert bob.request("UNLOCK", f"{bob_dav}/doc.txt", headers=USER_LOCK).status_code == 412
    p = bob.request("PROPFIND", f"{bob_dav}/doc.txt", headers={"Depth": "0"}, data=PROPS)
    assert _prop(p.text, "lock") == ""
    assert alice.put(alice_file, data=b"three").status_code == 204

    # The same over OCS.
    fid = _prop(p.text.replace("oc:fileid", "nc:fileid"), "fileid")
    url = f"{base}/ocs/v2.php/apps/files_lock/lock/{fid}?format=json"
    r = bob.put(url, headers=OCS)
    assert r.status_code == 200, r.text
    data = r.json()["ocs"]["data"]
    assert data["userId"] == "bob" and data["type"] == 0 and data["token"].startswith("files_lock/")
    assert alice.put(alice_file, data=b"four").status_code == 423
    assert bob.delete(url, headers=OCS).status_code == 200
    assert alice.put(alice_file, data=b"five").status_code == 204

    bob.request("DELETE", bob_dav)
    # The share also notified Alice; later tests compare her notifications.
    alice.delete(f"{base}/ocs/v2.php/apps/notifications/api/v2/notifications", headers=OCS)


def test_capability(target):
    s = _session(target, "bob")
    r = s.get(f"{target['base_url']}/ocs/v2.php/cloud/capabilities?format=json", headers=OCS)
    files = r.json()["ocs"]["data"]["capabilities"]["files"]
    assert files["locking"] == "1.0" and files["api-feature-lock-type"] is True


def test_a_reader_cannot_lock(target):
    """A lock keeps others from writing, so taking one needs the right to
    write. Regression it would catch: only the lock itself was looked at."""
    base = target["base_url"]
    bob, alice = _session(target, "bob"), _session(target, "Alice")
    alice_uid = target["users"]["Alice"]["login"]
    d = f"lockro-{uuid.uuid4().hex[:8]}"
    bob_file = f"{base}/remote.php/dav/files/bob/{d}/doc.txt"
    assert bob.request("MKCOL", bob_file.rsplit("/", 1)[0]).status_code == 201
    assert bob.put(bob_file, data=b"one").status_code == 201
    try:
        _share(target, "bob", "Alice", d, editor=False)
        alice_file = f"{base}/remote.php/dav/files/{alice_uid}/{d}/doc.txt"
        assert alice.request("PROPFIND", alice_file, headers={"Depth": "0"}).status_code == 207

        r = alice.request("LOCK", alice_file, headers=USER_LOCK)
        p = alice.request("PROPFIND", alice_file, headers={"Depth": "0"}, data=PROPS)
        fid = _prop(p.text.replace("oc:fileid", "nc:fileid"), "fileid")
        o = alice.put(f"{base}/ocs/v2.php/apps/files_lock/lock/{fid}?format=json", headers=OCS)
        # The reference refuses too, as an error of its own.
        reference = target.get("target") != "enoiko"
        assert r.status_code == (500 if reference else 403), r.text
        assert o.status_code == (500 if reference else 404), o.text
        assert _prop(p.text, "lock") == ""
        assert bob.put(bob_file, data=b"two").status_code == 204
    finally:
        bob.delete(bob_file.rsplit("/", 1)[0])
