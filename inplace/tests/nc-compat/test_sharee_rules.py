"""The share sheet offers people as the administrator's settings allow.

Nextcloud's sharing settings decide whom the share sheet lists: partial
matches only while enumeration is on, only people sharing a group when so
restricted, exact matches by the full-match switches, nobody for a user in
a group excluded from sharing, no groups when group sharing is off.
Regression it would catch: Enoiko listed everybody whatever the settings
said, so a server whose administrator hid the user list showed it after the
move (found with Nextcloud's Behat sharees suite). Runs against the
reference too.
"""

from __future__ import annotations

import uuid

import pytest
import requests

OCS = {"OCS-APIRequest": "true"}
J = {"format": "json"}
CONFIG = "/ocs/v2.php/apps/provisioning_api/api/v1/config/apps/core"
SHAREES = "/ocs/v2.php/apps/files_sharing/api/v1/sharees"
KEYS = ("shareapi_allow_share_dialog_user_enumeration", "shareapi_restrict_user_enumeration_to_group",
        "shareapi_restrict_user_enumeration_full_match_user_id", "shareapi_only_share_with_group_members",
        "shareapi_exclude_groups", "shareapi_exclude_groups_list", "shareapi_allow_group_sharing")


def _session(target, uid, secret):
    cred = target["users"][uid]
    s = requests.Session()
    s.auth = (cred["login"], cred[secret])
    s.headers.update(OCS)
    return s


@pytest.fixture
def world(target):
    base = target["base_url"]
    admin = _session(target, "admin", "password")
    bob = _session(target, "bob", "app_password")
    alice, bob_uid = target["users"]["Alice"]["login"], target["users"]["bob"]["login"]
    group = f"rules{uuid.uuid4().hex[:8]}"
    assert admin.post(f"{base}/ocs/v2.php/cloud/groups", params=J, data={"groupid": group}).status_code == 200

    def config(**values):
        for k, v in values.items():
            assert admin.post(f"{base}{CONFIG}/{k}", params=J, data={"value": v}).status_code == 200

    def join(uid):
        r = admin.post(f"{base}/ocs/v2.php/cloud/users/{uid}/groups", params=J, data={"groupid": group})
        assert r.status_code == 200, r.text

    def search(term, **extra):
        r = bob.get(f"{base}{SHAREES}", params={**J, "search": term, "itemType": "file", **extra})
        assert r.status_code == 200, r.text
        d = r.json()["ocs"]["data"]
        return ([u["value"]["shareWith"] for u in d["exact"]["users"]],
                [u["value"]["shareWith"] for u in d["users"]],
                [g["value"]["shareWith"] for g in d["exact"]["groups"] + d["groups"]])

    try:
        yield config, join, search, alice, bob_uid, group
    finally:
        for k in KEYS:
            admin.delete(f"{base}{CONFIG}/{k}", params=J)
        admin.delete(f"{base}/ocs/v2.php/cloud/groups/{group}", params=J)


def test_enumeration_off_leaves_exact_matches(world):
    config, _, search, alice, _, _ = world
    assert alice in search(alice[:3])[1]
    config(shareapi_allow_share_dialog_user_enumeration="no")
    assert search(alice[:3])[:2] == ([], [])
    assert search(alice)[0] == [alice]
    config(shareapi_restrict_user_enumeration_full_match_user_id="no")
    assert search(alice)[0] == []


def test_enumeration_restricted_to_groups(world):
    config, join, search, alice, bob, group = world
    config(shareapi_restrict_user_enumeration_to_group="yes")
    assert alice not in search(alice[:3])[1]
    join(alice)
    join(bob)
    assert alice in search(alice[:3])[1]
    assert group in search(group)[2]


def test_only_share_with_group_members(world):
    config, join, search, alice, bob, group = world
    config(shareapi_only_share_with_group_members="yes")
    assert search(alice)[0] == []
    assert group not in search(group)[2]
    join(alice)
    join(bob)
    assert search(alice)[0] == [alice]
    assert group in search(group)[2]


def test_excluded_from_sharing_finds_nobody(world):
    config, join, search, alice, bob, group = world
    join(bob)
    config(shareapi_exclude_groups="yes", shareapi_exclude_groups_list=f'["{group}"]')
    assert search(alice) == ([], [], [])
    config(shareapi_exclude_groups="allow")
    assert search(alice)[0] == [alice]


def test_group_sharing_off(world):
    config, _, search, _, _, group = world
    assert group in search(group)[2]
    config(shareapi_allow_group_sharing="no")
    assert search(group)[2] == []


@pytest.fixture
def share(target, world):
    """Bob shares a file of his; answers (OCS statuscode, message)."""
    base = target["base_url"]
    bob = _session(target, "bob", "app_password")
    uid = target["users"]["bob"]["login"]
    name = f"rules-{uuid.uuid4().hex[:8]}.txt"
    url = f"{base}/remote.php/dav/files/{uid}/{name}"
    assert bob.put(url, data=b"x").status_code in (201, 204)

    def make(**data):
        r = bob.post(f"{base}/ocs/v2.php/apps/files_sharing/api/v1/shares", params=J,
                     data={"path": f"/{name}", **data})
        meta = r.json()["ocs"]["meta"]
        if r.status_code == 200:
            bob.delete(f"{base}/ocs/v2.php/apps/files_sharing/api/v1/shares/{r.json()['ocs']['data']['id']}",
                       params=J)
        return meta["statuscode"], meta["message"]

    try:
        yield make
    finally:
        bob.delete(url)


def test_settings_refuse_new_shares(world, share):
    """The same settings refuse a share, with Nextcloud's words."""
    config, join, _, alice, bob, group = world
    config(shareapi_only_share_with_group_members="yes")
    assert share(shareType=0, shareWith=alice) == (403, "Sharing is only allowed with group members.")
    assert share(shareType=1, shareWith=group) == (403, "Sharing is only allowed within your own groups.")
    join(alice)
    join(bob)
    assert share(shareType=0, shareWith=alice)[0] == 200
    assert share(shareType=1, shareWith=group)[0] == 200
    config(shareapi_allow_group_sharing="no")
    assert share(shareType=1, shareWith=group) == (403, "Group sharing is not allowed.")
    config(shareapi_exclude_groups="yes", shareapi_exclude_groups_list=f'["{group}"]')
    assert share(shareType=3) == (403, "Sharing is not allowed for you.")
