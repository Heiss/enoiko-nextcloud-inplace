"""Calendars with a public link, ``?export``, and what others see of private
and confidential entries, like Nextcloud.

Regressions it would catch: ``405`` on publishing a calendar, and dead links
for everybody who subscribed to one before the move; and recipients of a
shared calendar reading what its owner marked as private (decisions
``nc-public-calendars.md`` and ``nc-event-privacy.md``). Runs against the
reference too.
"""

from __future__ import annotations

import re
import uuid

import pytest
import requests

NS = ('xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns" '
      'xmlns:cs="http://calendarserver.org/ns/" xmlns:cal="urn:ietf:params:xml:ns:caldav"')
XML = {"Content-Type": "application/xml"}
ICS = {"Content-Type": "text/calendar"}
PUBLISH = f"<cs:publish-calendar {NS}/>"
UNPUBLISH = f"<cs:unpublish-calendar {NS}/>"
PROPS = (f"<d:propfind {NS}><d:prop><d:displayname/><cs:publish-url/><cs:allowed-sharing-modes/>"
         "<oc:read-only/><oc:owner-principal/><d:current-user-privilege-set/></d:prop></d:propfind>")
QUERY = (f"<cal:calendar-query {NS}><d:prop><d:getetag/><cal:calendar-data/></d:prop><cal:filter>"
         '<cal:comp-filter name="VCALENDAR"><cal:comp-filter name="VEVENT"/></cal:comp-filter>'
         "</cal:filter></cal:calendar-query>")
MKCOL = (f"<d:mkcol {NS}><d:set><d:prop><d:resourcetype><d:collection/><cal:calendar/>"
         "</d:resourcetype><d:displayname>Team; plans</d:displayname></d:prop></d:set></d:mkcol>")
ALARM = "BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT5M\r\nDESCRIPTION:a\r\nEND:VALARM\r\n"


def entry(uid, title, cls, start="20270101", more=""):
    return (f"BEGIN:VEVENT\r\nUID:{uid}\r\nDTSTAMP:20261223T100000Z\r\nDTSTART:{start}T100000Z\r\n"
            f"DTEND:{start}T110000Z\r\nSUMMARY:{title}\r\nCLASS:{cls}\r\nLOCATION:here\r\n"
            f"{more}{ALARM}END:VEVENT\r\n")


def ics(*entries):
    return ("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//x//y\r\n" + "".join(entries)
            + "END:VCALENDAR\r\n")


class Dav:
    def __init__(self, target, login=None):
        self.base = target["base_url"]
        self.s = requests.Session()
        if login:
            cred = target["users"][login]
            self.s.auth = (cred["login"], cred["app_password"])

    def __call__(self, method, path, body=None, **headers):
        self.s.cookies.clear()
        return self.s.request(method, f"{self.base}/remote.php/dav/{path}", data=body, headers=headers)


@pytest.fixture
def cal(target):
    """Alice's calendar with entries of every class."""
    dav, uri = Dav(target, "Alice"), f"pub-{uuid.uuid4().hex[:8]}"
    at = f"calendars/Alice/{uri}/"
    assert dav("MKCOL", at, MKCOL, **XML).status_code == 201
    for uid, body in {
        "open": ics(entry("open", "Party", "PUBLIC")),
        "own": ics(entry("own", "Diary", "PRIVATE")),
        "odd": ics(entry("odd", "Strange", "X-MINE")),
        "busy": ics(entry("busy", "Doctor", "CONFIDENTIAL")),
        # What counts is the class of the series.
        "series": ics(entry("series", "Weekly", "PUBLIC", more="RRULE:FREQ=WEEKLY;COUNT=3\r\n"),
                      entry("series", "Moved", "PRIVATE", "20270109",
                            "RECURRENCE-ID:20270108T100000Z\r\n")),
    }.items():
        assert dav("PUT", f"{at}{uid}.ics", body, **ICS).status_code == 201, uid
    yield dav, at, uri
    dav("DELETE", at)


def _token(dav, at):
    r = dav("PROPFIND", at, PROPS, Depth="0")
    found = re.search(r"publish-url><d:href>[^<]*/public-calendars/([^<]+)<", r.text)
    return found and found.group(1)


@pytest.fixture
def link(cal):
    dav, at, _ = cal
    assert dav("POST", at, PUBLISH, **XML).status_code == 202
    return f"public-calendars/{_token(dav, at)}"


def _objects(r):
    assert r.status_code == 207, r.text
    return sorted(re.findall(r"/([\w-]+)\.ics<", r.text))


def test_a_link_is_made_and_taken_back(target, cal, link):
    dav, at, _ = cal
    anyone = Dav(target)
    assert re.fullmatch(r"public-calendars/\w{16}", link)
    # Once more leaves the address people have.
    assert dav("POST", at, PUBLISH, **XML).status_code == 202
    assert link.endswith(_token(dav, at))
    assert "can-be-published" in dav("PROPFIND", at, PROPS, Depth="0").text
    assert anyone("GET", f"{link}?export").status_code == 200
    assert dav("POST", at, UNPUBLISH, **XML).status_code == 200
    assert _token(dav, at) is None
    assert anyone("GET", f"{link}?export").status_code == 404
    assert anyone("PROPFIND", f"{link}/", PROPS, Depth="0").status_code == 404
    assert dav("POST", at, f"<x {NS}/>", **XML).status_code == 501


def test_what_a_visitor_sees(target, link):
    anyone = Dav(target)
    r = anyone("PROPFIND", f"{link}/", PROPS, Depth="0")
    assert r.status_code == 207
    for part in ("<d:displayname>Team; plans (Alice)</d:displayname>",
                 "<oc:read-only>1</oc:read-only>", "principals/users/Alice"):
        assert part in r.text
    assert "write" not in r.text
    seen = ["busy", "open", "series"]
    r = anyone("PROPFIND", f"{link}/", PROPS, Depth="1")
    assert _objects(r) == seen
    assert "write" not in r.text and "Alice/" not in r.text.replace("users/Alice/", "")
    assert _objects(anyone("REPORT", f"{link}/", QUERY, Depth="1")) == seen
    assert "Party" in anyone("GET", f"{link}/open.ics").text
    assert "VALARM" not in anyone("GET", f"{link}/open.ics").text
    for hidden in ("own", "odd", "nothing"):
        assert anyone("GET", f"{link}/{hidden}.ics").status_code == 404
    busy = anyone("GET", f"{link}/busy.ics").text
    assert "SUMMARY:Busy" in busy and "Doctor" not in busy and "LOCATION" not in busy


def test_a_visitor_changes_nothing(target, cal, link):
    dav, at, _ = cal
    anyone = Dav(target)
    for method, path, body in (
        ("PUT", f"{link}/new.ics", ics(entry("new", "New", "PUBLIC"))),
        ("PUT", f"{link}/open.ics", ics(entry("open", "New", "PUBLIC"))),
        ("DELETE", f"{link}/open.ics", None),
        ("DELETE", f"{link}/", None),
        ("PROPPATCH", f"{link}/", f"<d:propertyupdate {NS}><d:set><d:prop><d:displayname>x"
                                  "</d:displayname></d:prop></d:set></d:propertyupdate>"),
        ("POST", f"{link}/", UNPUBLISH),
        ("PROPFIND", "public-calendars/nothing/", PROPS),
    ):
        assert anyone(method, path, body, **XML).status_code in (403, 404, 501), (method, path)
    assert _objects(dav("REPORT", at, QUERY, Depth="1")) == ["busy", "odd", "open", "own", "series"]
    assert "Party" in dav("GET", f"{at}open.ics").text


def test_a_calendar_as_one_file(target, cal, link):
    dav, at, uri = cal
    r = dav("GET", f"{at}?export")
    assert r.headers["Content-Type"] == "text/calendar;charset=UTF-8"
    assert re.fullmatch(rf'attachment; filename="{uri}-\d{{4}}-\d\d-\d\d\.ics"',
                        r.headers["Content-Disposition"])
    text = r.text.replace("\r\n ", "")
    assert text.count("BEGIN:VCALENDAR") == 1 and text.count("BEGIN:VEVENT") == 6
    for line in ("X-WR-CALNAME:Team\\; plans", "SUMMARY:Diary", "SUMMARY:Doctor",
                 "REFRESH-INTERVAL;VALUE=DURATION:PT4H"):
        assert f"{line}\r\n" in text, line
    text = Dav(target)("GET", f"{link}?export").text.replace("\r\n ", "")
    assert "X-WR-CALNAME:Team\\; plans (Alice)\r\n" in text
    assert text.count("BEGIN:VEVENT") == 4
    assert not re.search("Diary|Strange|Doctor|VALARM", text)


@pytest.mark.parametrize("writes", [False, True])
def test_what_a_recipient_sees(target, cal, writes):
    dav, _, uri = cal
    bob = Dav(target, "bob")
    _share(target, dav, uri, writes)
    at = f"calendars/bob/{uri}_shared_by_Alice/"
    assert _objects(bob("REPORT", at, QUERY, Depth="1")) == ["busy", "open", "series"]
    assert _objects(bob("PROPFIND", at, Depth="1")) == ["busy", "open", "series"]
    for hidden in ("own", "odd"):
        assert bob("GET", f"{at}{hidden}.ics").status_code == 404
        assert bob("DELETE", f"{at}{hidden}.ics").status_code == 404
        r = bob("PUT", f"{at}{hidden}.ics", ics(entry(hidden, "Mine", "PUBLIC")), **ICS)
        assert r.status_code == (409 if writes else 403) or not writes and r.status_code == 404
    busy = bob("GET", f"{at}busy.ics").text
    assert ("Doctor" in busy, "SUMMARY:Busy" in busy) == (writes, not writes)
    assert ("VALARM" in bob("GET", f"{at}open.ics").text) == writes
    assert "Moved" in bob("GET", f"{at}series.ics").text
    assert "Diary" in dav("GET", f"calendars/Alice/{uri}/own.ics").text


def _share(target, dav, uri, writes):
    if target.get("target") != "enoiko":
        more = "<oc:read-write/>" if writes else ""
        r = dav("POST", f"calendars/Alice/{uri}/", f"<oc:share {NS}><oc:set><d:href>principal:"
                f"principals/users/bob</d:href>{more}</oc:set></oc:share>", **XML)
        assert r.status_code == 200
        return
    # Enoiko shares calendars in its own pages.
    base = target["base_url"]
    headers = {}
    ids = {}
    for who in ("Alice", "bob"):
        u = target["users"][who]
        r = requests.post(f"{base}/api/auth/login",
                          json={"username": u["login"], "password": u["password"]})
        headers[who] = {"Authorization": f"Bearer {r.json()['access_token']}"}
        me = requests.get(f"{base}/api/auth/me", headers=headers[who]).json()
        ids[who] = me["full"]["user"]["id"]
    cals = requests.get(f"{base}/api/calendars", headers=headers["Alice"]).json()
    cals = cals if isinstance(cals, list) else cals["items"]
    # The one of this test is the youngest of that name.
    mine = max((c for c in cals if c["name"] == "Team; plans"), key=lambda c: c["created_at"])
    r = requests.post(f"{base}/api/grants", headers=headers["Alice"], json={
        "subject": {"type": "user", "id": ids["bob"]},
        "resource": {"type": "calendar", "id": mine["id"]},
        "role": "editor" if writes else "viewer"})
    assert r.status_code in (200, 201), r.text
