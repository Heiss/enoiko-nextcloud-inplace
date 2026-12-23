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


def _ics(uid, body):
    return (
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//compat//EN\r\nBEGIN:VEVENT\r\n"
        f"UID:{uid}\r\nDTSTAMP:20260101T000000Z\r\n{body}END:VEVENT\r\nEND:VCALENDAR\r\n"
    )


def test_upcoming_events(target):
    """The calendar widget, as the Calendar app fills it.

    Regression it would catch: no ``calendar`` widget, so the apps showed
    no upcoming events; or a daily series shown at its first (past)
    instance, a running, cancelled or far-off event listed.
    """
    import datetime as dt

    base = target["base_url"]
    alice = _session(target, "Alice")
    login = target["users"]["Alice"]["login"]
    w = _data(alice.get(f"{base}{API}/v1/widgets"))["calendar"]
    assert w["title"] == "Upcoming events" and w["order"] == 2
    assert w["item_api_versions"] == [1, 2] and w["reload_interval"] == 600

    tag = uuid.uuid4().hex[:6]
    now = dt.datetime.now(dt.UTC).replace(microsecond=0)
    f = lambda d: d.strftime("%Y%m%dT%H%M%SZ")  # noqa: E731
    # Half a minute more, or a second on the way here makes it "in 59 minutes".
    daily_first = now - dt.timedelta(days=3) + dt.timedelta(hours=1, seconds=30)
    events = {
        f"daily-{tag}": f"DTSTART:{f(daily_first)}\r\nRRULE:FREQ=DAILY\r\nSUMMARY:Daily {tag}\r\n",
        f"run-{tag}": f"DTSTART:{f(now - dt.timedelta(minutes=30))}\r\n"
        f"DTEND:{f(now + dt.timedelta(minutes=30))}\r\nSUMMARY:Running {tag}\r\n",
        f"off-{tag}": f"DTSTART:{f(now + dt.timedelta(hours=2))}\r\nSTATUS:CANCELLED\r\nSUMMARY:Off {tag}\r\n",
        f"far-{tag}": f"DTSTART:{f(now + dt.timedelta(days=20))}\r\nSUMMARY:Far {tag}\r\n",
    }
    cal = f"{base}/remote.php/dav/calendars/{login}/personal"
    try:
        for uid, body in events.items():
            r = requests.put(f"{cal}/{uid}.ics", data=_ics(uid, body), auth=alice.auth,
                             headers={"Content-Type": "text/calendar"})
            assert r.status_code in (201, 204), r.text
        d = _data(alice.get(f"{base}{API}/v2/widget-items",
                            params={"widgets[]": "calendar", "limit": "30"}))["calendar"]
        mine = [i for i in d["items"] if tag in i["title"]]
        assert [i["title"] for i in mine] == [f"Daily {tag}"]
        item = mine[0]
        assert set(item) == FIELDS
        assert item["subtitle"] == "in 1 hour"
        assert int(item["sinceId"]) == int((daily_first + dt.timedelta(days=3)).timestamp())
        assert item["link"].endswith(f"/apps/calendar/?objectId=daily-{tag}")
        assert item["iconUrl"].startswith("data:image/svg+xml,%3Csvg")
        assert d["emptyContentMessage"] == ""
        starts = [int(i["sinceId"]) for i in d["items"]]
        assert starts == sorted(starts)
        v1 = _data(alice.get(f"{base}{API}/v1/widget-items", params={"widgets[]": "calendar"}))
        assert any(i["title"] == f"Daily {tag}" for i in v1["calendar"])
    finally:
        for uid in events:
            requests.delete(f"{cal}/{uid}.ics", auth=alice.auth)


def test_notes_widget(target):
    """The Notes widget lists notes, favourites first, with an excerpt.

    Regression it would catch: no ``notes`` widget; the title repeated in
    the excerpt; a v2 answer Nextcloud does not give.
    """
    base = target["base_url"]
    alice = _session(target, "Alice")
    w = _data(alice.get(f"{base}{API}/v1/widgets"))["notes"]
    assert w["title"] == "Notes" and w["order"] == 30 and w["item_api_versions"] == [1]
    assert w["buttons"][0]["type"] == "new"

    tag = uuid.uuid4().hex[:6]
    notes = f"{base}/index.php/apps/notes/api/v1/notes"
    plain = requests.post(notes, json={"title": f"Plain {tag}", "content": f"Plain {tag}\nbody *text*"},
                          auth=alice.auth).json()
    fav = requests.post(notes, json={"title": f"Fav {tag}", "content": f"Fav {tag}\nstarred", "favorite": True},
                        auth=alice.auth).json()
    try:
        d = _data(alice.get(f"{base}{API}/v1/widget-items", params={"widgets[]": "notes", "limit": "30"}))
        mine = [i for i in d["notes"] if tag in i["title"]]
        assert [i["title"] for i in mine] == [f"Fav {tag}", f"Plain {tag}"]
        assert mine[1]["subtitle"] == "body text"
        assert mine[1]["link"].endswith(f"/apps/notes/note/{plain['id']}")
        assert mine[0]["iconUrl"].endswith("/core/img/actions/starred.svg")
        assert mine[1]["sinceId"] == str(plain["modified"])
        v2 = _data(alice.get(f"{base}{API}/v2/widget-items", params={"widgets[]": "notes"}))
        assert "notes" not in v2
    finally:
        for n in (plain, fav):
            requests.delete(f"{notes}/{n['id']}", auth=alice.auth)
