"""The dashboard's widgets answer like Nextcloud's.

The Android app's home-screen widget lists ``apps/dashboard/api/v1/widgets``
and shows ``widget-items``; the web dashboard keeps its layout under
``v3/layout``. Regression it would catch: the whole API answered 404, so
the widget picker stayed empty (decision ``nc-dashboard.md``). Runs
against the reference too.
"""

from __future__ import annotations

import uuid

import requests

OCS = {"OCS-APIRequest": "true"}
API = "/ocs/v2.php/apps/dashboard/api"
STATUS = "/ocs/v2.php/apps/user_status/api/v1/user_status"
FIELDS = {"subtitle", "title", "link", "iconUrl", "overlayIconUrl", "sinceId"}


def _session(target, uid):
    cred = target["users"][uid]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    s.headers.update(OCS)
    s.params = {"format": "json"}
    return s


def _data(r):
    assert r.status_code == 200, r.text
    return r.json()["ocs"]["data"]


def test_widgets_and_items(target):
    base = target["base_url"]
    alice, bob = _session(target, "Alice"), _session(target, "bob")
    bob_uid = target["users"]["bob"]["login"]

    w = _data(alice.get(f"{base}{API}/v1/widgets"))
    for wid, versions in (("activity", [1, 2]), ("files-favorites", [2]), ("user_status", [1, 2])):
        assert w[wid]["id"] == wid
        assert w[wid]["item_api_versions"] == versions
        for key in ("title", "order", "icon_url", "item_icons_round", "reload_interval"):
            assert key in w[wid]
    # A widget without buttons leaves the key out.
    assert "buttons" not in w["user_status"] and w["activity"]["buttons"][0]["type"] == "more"
    assert w["activity"]["title"] == "Recent activity"
    assert w["files-favorites"]["title"] == "Favorite files"

    # Bob chooses a message: Alice's "Recent statuses" lists it, newest first.
    msg = f"dash-{uuid.uuid4().hex[:6]}"
    r = bob.put(f"{base}{STATUS}/message/custom", data={"message": msg, "statusIcon": "🍕"})
    assert r.status_code == 200, r.text
    try:
        d = _data(alice.get(f"{base}{API}/v2/widget-items", params={"widgets[]": "user_status"}))
        items = d["user_status"]["items"]
        assert items and set(items[0]) == FIELDS
        assert items[0]["subtitle"].startswith(f"🍕 {msg}, ")
        assert items[0]["link"].endswith(f"/u/{bob_uid}")
        assert int(items[0]["sinceId"]) > 0
        # v1 is a bare list per widget.
        d = _data(alice.get(f"{base}{API}/v1/widget-items", params={"widgets[]": "user_status"}))
        assert isinstance(d["user_status"], list)
        # Nothing newer than what was shown.
        d = _data(
            alice.get(
                f"{base}{API}/v2/widget-items",
                params={"widgets[]": "user_status", "sinceIds[user_status]": items[0]["sinceId"]},
            )
        )
        assert all(i["subtitle"] != items[0]["subtitle"] for i in d["user_status"]["items"])
    finally:
        bob.delete(f"{base}{STATUS}/message")

    # Favourites: v2 only; an empty widget says so.
    d = _data(alice.get(f"{base}{API}/v2/widget-items", params={"widgets[]": "files-favorites"}))
    fav = d["files-favorites"]
    assert set(fav) == {"items", "emptyContentMessage", "halfEmptyContentMessage"}
    assert fav["emptyContentMessage"] == ("" if fav["items"] else "No favorites")
    assert _data(alice.get(f"{base}{API}/v1/widget-items", params={"widgets[]": "files-favorites"})) == []

    d = _data(alice.get(f"{base}{API}/v2/widget-items", params={"widgets[]": "activity", "limit": 2}))
    act = d["activity"]
    assert len(act["items"]) <= 2
    for i in act["items"]:
        assert set(i) == FIELDS and i["sinceId"].isdigit()


def test_favorite_file_is_listed(target):
    base = target["base_url"]
    alice = _session(target, "Alice")
    login = target["users"]["Alice"]["login"]
    name = f"dash-{uuid.uuid4().hex[:8]}.txt"
    dav = f"{base}/remote.php/dav/files/{login}/{name}"
    plain = requests.Session()
    plain.auth = alice.auth
    assert plain.put(dav, data=b"x").status_code in (201, 204)
    try:
        body = (
            '<?xml version="1.0"?><d:propertyupdate xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">'
            "<d:set><d:prop><oc:favorite>1</oc:favorite></d:prop></d:set></d:propertyupdate>"
        )
        r = plain.request("PROPPATCH", dav, data=body, headers={"Content-Type": "text/xml"})
        assert r.status_code == 207, r.text
        d = _data(alice.get(f"{base}{API}/v2/widget-items", params={"widgets[]": "files-favorites", "limit": 30}))
        mine = [i for i in d["files-favorites"]["items"] if i["title"] == name]
        assert mine, d
        assert "/f/" in mine[0]["link"] and "preview" in mine[0]["iconUrl"]
        assert mine[0]["sinceId"] == "0"
    finally:
        plain.delete(dav)


def test_layout_and_statuses(target):
    base = target["base_url"]
    s = _session(target, "bob")
    before = _data(s.get(f"{base}{API}/v3/layout"))["layout"]
    try:
        d = _data(s.post(f"{base}{API}/v3/layout", data={"layout[]": ["user_status", "activity"]}))
        assert d == {"layout": ["user_status", "activity"]}
        assert _data(s.get(f"{base}{API}/v3/layout")) == {"layout": ["user_status", "activity"]}
        # Without widgets[], the items follow the layout.
        d = _data(s.get(f"{base}{API}/v2/widget-items"))
        assert set(d) == {"user_status", "activity"}
        d = _data(s.post(f"{base}{API}/v3/statuses", data={"statuses[]": ["weather"]}))
        assert d == {"statuses": ["weather"]}
        assert _data(s.get(f"{base}{API}/v3/statuses")) == {"statuses": ["weather"]}
    finally:
        s.post(f"{base}{API}/v3/layout", data={"layout[]": before})
        s.post(f"{base}{API}/v3/statuses", data={"statuses[]": []})
