"""The share sheet's recipient search answers like Nextcloud's.

Every app asks ``sharees`` while a name is typed into the share sheet.
Regression it would catch: upstream offered lowercase usernames without
display names, no groups and no addresses, so the apps offered ``alice``
instead of "Alice …" and could not share with a group or by mail
(decision ``nc-sharees.md``). Runs against the reference too.
"""

from __future__ import annotations

import uuid

import requests

OCS = {"OCS-APIRequest": "true"}
API = "/ocs/v2.php/apps/files_sharing/api/v1/sharees"


def _search(target, api=API, **params):
    cred = target["users"]["bob"]
    return requests.get(f"{target['base_url']}{api}", headers=OCS,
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


def test_v1_answers_the_same(target):
    """Scripts and Nextcloud's own Behat suites ask v1; Enoiko served only
    v2 and answered v1 with 998, which failed nearly every sharees row."""
    alice = target["users"]["Alice"]["login"]
    r = _search(target, api=API.replace("/v2.php/", "/v1.php/"), search=alice.lower(), itemType="file")
    assert r.status_code == 200 and r.json()["ocs"]["meta"]["statuscode"] == 100, r.text
    exact = r.json()["ocs"]["data"]["exact"]["users"]
    assert [u["value"] for u in exact] == [{"shareType": 0, "shareWith": alice}]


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


def test_contacts_are_offered_by_name_and_address(target):
    cred = target["users"]["bob"]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    tag = uuid.uuid4().hex[:8]
    email = f"zed-{tag}@example.org"
    card = f"{target['base_url']}/remote.php/dav/addressbooks/users/{cred['login']}/contacts/pin-{tag}.vcf"
    vcard = (f"BEGIN:VCARD\r\nVERSION:3.0\r\nUID:pin-{tag}\r\nFN:Zed Q{tag}\r\n"
             f"N:Q{tag};Zed;;;\r\nEMAIL;TYPE=HOME:{email}\r\nEND:VCARD\r\n")
    r = s.put(card, data=vcard.encode(), headers={"Content-Type": "text/vcard; charset=utf-8"})
    assert r.status_code in (201, 204), r.text
    try:
        d = _search(target, search=f"Q{tag}", itemType="file").json()["ocs"]["data"]
        found = [e for e in d["emails"] if e["value"]["shareWith"] == email]
        assert len(found) == 1, d["emails"]
        assert found[0]["label"] == f"Zed Q{tag} ({email})"
        assert found[0]["value"]["shareType"] == 4
        d = _search(target, search=email, itemType="file").json()["ocs"]["data"]
        assert [e["value"]["shareWith"] for e in d["exact"]["emails"]] == [email]
        assert d["exact"]["emails"][0]["name"] == f"Zed Q{tag}"
    finally:
        s.delete(card)


def test_autocomplete_offers_addresses(target):
    """Found by Nextcloud's Behat suites: `shareTypes[]=4` gave nothing. A
    contact that is found comes with all of its addresses."""
    cred = target["users"]["Alice"]
    auth = (cred["login"], cred["app_password"])
    tag = uuid.uuid4().hex[:8]
    card = f"{target['base_url']}/remote.php/dav/addressbooks/users/{cred['login']}/contacts/pin-{tag}.vcf"
    first, second = f"one-{tag}@example.org", f"two-{tag}@example.org"
    vcard = (
        f"BEGIN:VCARD\r\nVERSION:3.0\r\nUID:pin-{tag}\r\nFN:Zoe {tag}\r\n"
        f"EMAIL;TYPE=HOME:{first}\r\nEMAIL;TYPE=WORK:{second}\r\nEND:VCARD\r\n"
    )

    def ask(search, kind="4"):
        r = requests.get(
            f"{target['base_url']}/ocs/v2.php/core/autocomplete/get", auth=auth,
            headers={"OCS-APIRequest": "true"},
            params={"format": "json", "itemType": "files", "itemId": "1",
                    "shareTypes[]": kind, "search": search},
        )
        assert r.status_code == 200
        return [(e["id"], e["label"], e["source"]) for e in r.json()["ocs"]["data"]]

    assert requests.put(card, auth=auth, data=vcard, headers={"Content-Type": "text/vcard"}).status_code == 201
    try:
        both = [(m, f"Zoe {tag} ({m})", "emails") for m in (first, second)]
        assert ask(tag) == both
        assert ask(second) == both[::-1]
        assert ask(tag, "0") == []
        assert ask(f"someone-{tag}@else.org") == [
            (f"someone-{tag}@else.org",) * 2 + ("emails",)]
        # An account's address is found as the account, not as an address.
        assert ask("bob@example.com") == []
    finally:
        requests.delete(card, auth=auth)
