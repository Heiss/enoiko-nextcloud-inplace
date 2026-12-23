"""Who may see, change and delete a share of someone else's file.

On Nextcloud anyone who received a file with the right to share it sees
every share of it (``GET shares/{id}``, ``reshares=true``), but may change
or delete only their own: "You are not allowed to edit incoming shares"
and "Could not delete share", both 403. Regression it would catch: Enoiko
answered 404 to the reading and to both refusals (found with Nextcloud's
Behat sharing suite, "Get a share with a user with resharing rights",
"delete a share with a user with resharing rights that didn't receive
the share"). Runs against the reference too.
"""

from __future__ import annotations

import os
import subprocess
import uuid

import pytest
import requests

J = {"format": "json"}
SHARES = "/ocs/v2.php/apps/files_sharing/api/v1/shares"


@pytest.fixture(autouse=True)
def _fresh_rate_limit(target):
    """The reference allows few new shares per user and hour; these tests
    make several, so its counter starts empty."""
    if target.get("target") != "enoiko":
        container = os.environ.get("NC_REF_CONTAINER", "nc-compat-ref")
        subprocess.run(["docker", "exec", container, "php", "-r",
                        '(new PDO("sqlite:/var/www/html/data/nextcloud.db"))'
                        '->exec("DELETE FROM oc_ratelimit_entries");'],
                       check=True, capture_output=True)


def _session(target, uid):
    cred = target["users"][uid]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    s.headers.update({"OCS-APIRequest": "true"})
    return s


def test_resharer_sees_but_cannot_touch_others_share(target):
    base = target["base_url"]
    alice, bob = _session(target, "Alice"), _session(target, "bob")
    name = f"vis-{uuid.uuid4().hex[:8]}.txt"
    uid = target["users"]["Alice"]["login"]
    assert alice.put(f"{base}/remote.php/dav/files/{uid}/{name}", data=b"x").status_code in (201, 204)

    def share(who, bits):
        r = alice.post(f"{base}{SHARES}", params=J, data={
            "path": f"/{name}", "shareType": 0, "shareWith": target["users"][who]["login"],
            "permissions": bits})
        assert r.status_code == 200, r.text
        return r.json()["ocs"]["data"]["id"]

    share("bob", 19)
    other = share("admin", 17)
    try:
        r = bob.get(f"{base}{SHARES}/{other}", params=J)
        assert r.status_code == 200, r.text
        assert [s["id"] for s in r.json()["ocs"]["data"]] == [other]

        def refused(r):
            return r.status_code, r.json()["ocs"]["meta"]["message"]

        assert refused(bob.put(f"{base}{SHARES}/{other}", params=J, data={"permissions": 1})) == (
            403, "You are not allowed to edit incoming shares")
        assert refused(bob.delete(f"{base}{SHARES}/{other}", params=J)) == (
            403, "Could not delete share")
        assert bob.get(f"{base}{SHARES}/{other}", params=J).status_code == 200
    finally:
        alice.delete(f"{base}/remote.php/dav/files/{uid}/{name}")


def test_reshares_of_a_path(target):
    """``reshares=true&path=…`` lists every share of the item, whoever
    made it, for the owner and for a recipient who may share it (but not
    the share with that recipient); without ``reshares`` only the caller's
    own. Enoiko listed nothing for the
    recipient (Behat "getting all shares of a file with reshares")."""
    base = target["base_url"]
    alice, bob = _session(target, "Alice"), _session(target, "bob")
    name = f"vis-{uuid.uuid4().hex[:8]}.txt"
    uid = target["users"]["Alice"]["login"]
    admin, bob_uid = target["users"]["admin"]["login"], target["users"]["bob"]["login"]
    assert alice.put(f"{base}/remote.php/dav/files/{uid}/{name}", data=b"x").status_code in (201, 204)
    try:
        r = alice.post(f"{base}{SHARES}", params=J, data={
            "path": f"/{name}", "shareType": 0, "shareWith": bob_uid, "permissions": 19})
        assert r.status_code == 200, r.text
        r = bob.get(f"{base}{SHARES}", params={**J, "shared_with_me": "true"})
        target_path = next(s["file_target"] for s in r.json()["ocs"]["data"]
                           if s["path"].endswith(name) or s["file_target"].endswith(name))
        r = bob.post(f"{base}{SHARES}", params=J, data={
            "path": target_path, "shareType": 0, "shareWith": admin, "permissions": 17})
        assert r.status_code == 200, r.text

        def listed(s, path, **q):
            r = s.get(f"{base}{SHARES}", params={**J, "path": path, **q})
            assert r.status_code == 200, r.text
            return sorted(x["share_with"] or "link" for x in r.json()["ocs"]["data"])

        r = alice.post(f"{base}{SHARES}", params=J, data={"path": f"/{name}", "shareType": 3})
        assert r.status_code == 200, r.text
        assert listed(alice, f"/{name}", reshares="true") == sorted([bob_uid, admin, "link"])
        assert listed(alice, f"/{name}") == sorted([bob_uid, "link"])
        assert listed(bob, target_path, reshares="true") == sorted([admin, "link"])
        assert listed(bob, target_path) == [admin]
    finally:
        alice.delete(f"{base}/remote.php/dav/files/{uid}/{name}")


def test_same_name_from_two_people(target):
    """Two folders of the same name shared with one person land side by
    side, the second as "name (2)" (Behat "unique target names for incoming
    shares")."""
    base = target["base_url"]
    alice, bob, admin = (_session(target, u) for u in ("Alice", "bob", "admin"))
    name = f"same-{uuid.uuid4().hex[:8]}"
    bob_uid = target["users"]["bob"]["login"]
    made = []
    try:
        for who, s in (("Alice", alice), ("admin", admin)):
            uid = target["users"][who]["login"]
            url = f"{base}/remote.php/dav/files/{uid}/{name}"
            assert s.request("MKCOL", url).status_code == 201
            made.append((s, url))
            r = s.post(f"{base}{SHARES}", params=J, data={
                "path": f"/{name}", "shareType": 0, "shareWith": bob_uid, "permissions": 31})
            assert r.status_code == 200, r.text
        r = bob.request("PROPFIND", f"{base}/remote.php/dav/files/{bob_uid}/",
                        headers={"Depth": "1"})
        assert r.status_code == 207
        for want in (f"/{name}/", f"/{name}%20(2)/"):
            assert f"/remote.php/dav/files/{bob_uid}{want}" in r.text, want
    finally:
        for s, url in made:
            s.request("DELETE", url)


def test_write_into_share_counts_against_owner(target):
    """A recipient without space of their own can still change a file
    shared with them: on Nextcloud it is the owner's quota that counts.
    Enoiko checked the recipient's and answered 507 (Behat "Check quota of
    owners parent directory of a shared file")."""
    base = target["base_url"]
    alice, bob = _session(target, "Alice"), _session(target, "bob")
    admin = requests.Session()
    admin.auth = (target["users"]["admin"]["login"], target["users"]["admin"]["password"])
    admin.headers.update({"OCS-APIRequest": "true"})
    bob_uid, uid = target["users"]["bob"]["login"], target["users"]["Alice"]["login"]
    users = f"{base}/ocs/v2.php/cloud/users/{bob_uid}"
    name = f"quota-{uuid.uuid4().hex[:8]}.txt"
    assert alice.put(f"{base}/remote.php/dav/files/{uid}/{name}", data=b"x").status_code in (201, 204)
    try:
        r = alice.post(f"{base}{SHARES}", params=J, data={
            "path": f"/{name}", "shareType": 0, "shareWith": bob_uid, "permissions": 19})
        assert r.status_code == 200, r.text
        r = bob.get(f"{base}{SHARES}", params={**J, "shared_with_me": "true"})
        mine = next(s["file_target"] for s in r.json()["ocs"]["data"]
                    if s["uid_owner"] == uid and s["file_target"].lstrip("/").startswith("quota-"))
        assert admin.put(users, params=J, data={"key": "quota", "value": "0"}).status_code == 200
        r = bob.put(f"{base}/remote.php/dav/files/{bob_uid}{mine}", data=b"changed by bob")
        assert r.status_code == 204, r.text
    finally:
        admin.put(users, params=J, data={"key": "quota", "value": "none"})
        alice.delete(f"{base}/remote.php/dav/files/{uid}/{name}")


def test_list_names_the_recipients_place(target):
    """The sharer's list answers ``file_target`` with where the recipient
    has the item: "name (2).txt" when they have a file of that name. The
    answer to the creation still names it as the sharer does. Enoiko
    answered the sharer's own name (Behat "getting share info of a share",
    "/textfile0 (2).txt")."""
    base = target["base_url"]
    alice, bob = _session(target, "Alice"), _session(target, "bob")
    uid, bob_uid = target["users"]["Alice"]["login"], target["users"]["bob"]["login"]
    name = f"place-{uuid.uuid4().hex[:8]}"
    a_url = f"{base}/remote.php/dav/files/{uid}/{name}.txt"
    b_url = f"{base}/remote.php/dav/files/{bob_uid}/{name}.txt"
    assert alice.put(a_url, data=b"a").status_code in (201, 204)
    assert bob.put(b_url, data=b"b").status_code in (201, 204)
    try:
        r = alice.post(f"{base}{SHARES}", params=J, data={
            "path": f"/{name}.txt", "shareType": 0, "shareWith": bob_uid})
        assert r.status_code == 200, r.text
        assert r.json()["ocs"]["data"]["file_target"] == f"/{name}.txt"
        r = alice.get(f"{base}{SHARES}", params={**J, "path": f"/{name}.txt"})
        assert [s["file_target"] for s in r.json()["ocs"]["data"]] == [f"/{name} (2).txt"]
    finally:
        alice.delete(a_url)
        bob.delete(b_url)
