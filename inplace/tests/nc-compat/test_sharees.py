"""The share sheet's recipient search answers like Nextcloud's.

Every app asks ``sharees`` while a name is typed into the share sheet.
Regression it would catch: upstream offered lowercase usernames without
display names, no groups and no addresses, so the apps offered ``alice``
instead of "Alice …" and could not share with a group or by mail
(decision ``nc-sharees.md``). Runs against the reference too.
"""

from __future__ import annotations

import requests

OCS = {"OCS-APIRequest": "true"}
API = "/ocs/v2.php/apps/files_sharing/api/v1/sharees"


def _search(target, **params):
    cred = target["users"]["bob"]
    return requests.get(f"{target['base_url']}{API}", headers=OCS,
                        auth=(cred["login"], cred["app_password"]),
                        params={"format": "json", **params})


def test_users_by_name_with_their_nextcloud_uid(target):
    alice = target["users"]["Alice"]["login"]
    r = _search(target, search=alice.lower(), itemType="file")
    assert r.status_code == 200, r.text
    d = r.json()["ocs"]["data"]
    exact = d["exact"]["users"]
    assert [u["value"] for u in exact] == [{"shareType": 0, "shareWith": alice}]
    assert exact[0]["icon"] == "icon-user" and exact[0]["label"]
    for key in ("groups", "remotes", "emails"):
        assert key in d and key in d["exact"]

    # A part of the name finds her too, but not as an exact match.
    r = _search(target, search=alice[:3].lower(), itemType="file")
    d = r.json()["ocs"]["data"]
    assert alice in [u["value"]["shareWith"] for u in d["users"] + d["exact"]["users"]]


def test_the_caller_is_not_offered(target):
    bob = target["users"]["bob"]["login"]
    d = _search(target, search=bob, itemType="file").json()["ocs"]["data"]
    assert bob not in [u["value"]["shareWith"] for u in d["users"] + d["exact"]["users"]]


def test_an_address_is_offered_as_a_share_by_mail(target):
    d = _search(target, search="nobody-here@example.com", itemType="file").json()["ocs"]["data"]
    assert {"shareType": 4, "shareWith": "nobody-here@example.com"} in [
        e["value"] for e in d["exact"]["emails"]]
    d = _search(target, **{"search": "nobody-here@example.com", "itemType": "file",
                           "shareType[]": 0}).json()["ocs"]["data"]
    assert d["exact"]["emails"] == []


def test_item_type_is_required(target):
    r = _search(target, search="a")
    assert r.status_code == 400
    assert r.json()["ocs"]["meta"]["message"] == "Missing itemType"
