"""Clients create calendars, task lists and calendar subscriptions.

Gap it closes: below ``/remote.php/dav/calendars/<uid>/`` every new name
was 404, so no client could add a calendar or a task list, and Enoiko had
no subscribed web calendars. Every answer was measured on the reference;
the tests pass on both, but for the one that has the server fetch a feed.
"""

from __future__ import annotations

import http.server
import re
import threading
import time

import pytest
import requests

UID = "Alice"
NS = ('xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav" xmlns:cs="http://calendarserver.org/ns/" '
      'xmlns:a="http://apple.com/ns/ical/"')
XML = {"Content-Type": "application/xml; charset=utf-8"}
CACHED = {"X-NC-CalDAV-Webcal-Caching": "On"}


@pytest.fixture
def home(target):
    cred = target["users"][UID]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    s.url = f"{target['base_url']}/remote.php/dav/calendars/{UID}"
    yield s
    for uri in re.findall(rf"/calendars/{UID}/(pin-[^/<]+)/", s.request(
            "PROPFIND", f"{s.url}/", headers={"Depth": "1"}).text):
        s.delete(f"{s.url}/{uri}/", headers={"X-NC-CalDAV-No-Trashbin": "1"})


def props(s, uri, *names, depth="0", **headers):
    """The answered properties as text, prefixes and declarations removed."""
    r = s.request("PROPFIND", f"{s.url}/{uri}/", headers={"Depth": depth, **XML, **headers},
                  data=f"<d:propfind {NS}><d:prop>{''.join(f'<{n}/>' for n in names)}</d:prop></d:propfind>")
    assert r.status_code == 207, r.text
    ok = "".join(p for p in re.findall(r"<d:propstat>.*?</d:propstat>", r.text, re.S) if "200 OK" in p)
    return re.sub(r"(</?)\w+:", r"\1", re.sub(r'\sxmlns:\w+="[^"]*"', "", ok))


def mkcalendar(s, uri, inner="", **kw):
    body = f"<c:mkcalendar {NS}><d:set><d:prop>{inner}</d:prop></d:set></c:mkcalendar>"
    return s.request("MKCALENDAR", f"{s.url}/{uri}/", data=body, headers=XML, **kw).status_code


def mkcol(s, uri, kind, inner=""):
    body = (f"<d:mkcol {NS}><d:set><d:prop><d:resourcetype><d:collection/>{kind}</d:resourcetype>"
            f"{inner}</d:prop></d:set></d:mkcol>")
    return s.request("MKCOL", f"{s.url}/{uri}/", data=body, headers=XML).status_code


def source(url):
    return f"<cs:source><d:href>{url}</d:href></cs:source>"


def test_a_client_creates_a_task_list(home):
    inner = ("<d:displayname>Mk &amp; one</d:displayname><a:calendar-color>#112233FF</a:calendar-color>"
             '<c:supported-calendar-component-set><c:comp name="VTODO"/></c:supported-calendar-component-set>')
    assert mkcalendar(home, "pin-todo", inner) == 201
    assert mkcol(home, "pin-ext", "<c:calendar/>", inner) == 201
    for uri in ("pin-todo", "pin-ext"):
        got = props(home, uri, "d:displayname", "d:resourcetype", "a:calendar-color",
                    "c:supported-calendar-component-set")
        assert "<displayname>Mk &amp; one</displayname>" in got
        assert "<calendar/>" in got and "#112233FF" in got
        assert 'name="VTODO"' in got and "VEVENT" not in got, "a task list, not a calendar"
    ics = "\r\n".join(["BEGIN:VCALENDAR", "VERSION:2.0", "PRODID:-//Pin//EN", "BEGIN:VTODO", "UID:pin-t",
                       "DTSTAMP:20260101T000000Z", "SUMMARY:Do", "END:VTODO", "END:VCALENDAR", ""])
    url = f"{home.url}/pin-todo/pin-t.ics"
    assert home.put(url, data=ics, headers={"Content-Type": "text/calendar"}).status_code == 201
    assert "SUMMARY:Do" in home.get(url).text


def test_a_calendar_without_any_property(home):
    assert home.request("MKCALENDAR", f"{home.url}/pin-empty/").status_code == 201
    got = props(home, "pin-empty", "d:displayname", "c:supported-calendar-component-set")
    assert "<displayname>pin-empty</displayname>" in got
    assert "VEVENT" in got and "VTODO" in got
    assert home.delete(f"{home.url}/pin-empty/",
                       headers={"X-NC-CalDAV-No-Trashbin": "1"}).status_code == 204
    assert home.request("PROPFIND", f"{home.url}/pin-empty/", headers={"Depth": "0"}).status_code == 404


def test_what_cannot_be_created(home):
    assert home.request("MKCALENDAR", f"{home.url}/personal/").status_code == 405
    assert home.request("MKCALENDAR", f"{home.url}/").status_code == 405
    assert home.request("MKCALENDAR", f"{home.url}/personal/pin-sub/").status_code == 403
    assert home.request("MKCALENDAR", f"{home.url}/pin-nope/pin-sub/").status_code == 404
    assert home.request("MKCOL", f"{home.url}/pin-plain/").status_code == 403
    assert mkcol(home, "pin-plain", "") == 403
    assert mkcol(home, "pin-nosource", "<cs:subscribed/>") == 403
    assert home.request("MKCALENDAR", f"{home.url}/pin-bad/", data="<x", headers=XML).status_code == 400


def test_a_subscription_is_kept_for_the_client_to_fetch(home):
    # A reserved name: whoever fetches it gets nothing.
    feed = "https://feed.invalid/x.ics?a=1&amp;b=2"
    assert mkcol(home, "pin-sub", "<cs:subscribed/>", source(feed) + (
        "<d:displayname>Holidays</d:displayname><a:refreshrate>PT4H</a:refreshrate>")) == 201
    assert mkcol(home, "pin-sub", "<cs:subscribed/>", source(feed)) == 405

    names = ("d:displayname", "d:resourcetype", "cs:source", "a:refreshrate", "cs:subscribed-strip-todos",
             "a:calendar-order", "a:calendar-color")
    got = props(home, "pin-sub", *names)
    assert "<subscribed/>" in got and "<calendar/>" not in got
    assert f"<href>{feed}</href>" in got
    assert "<displayname>Holidays</displayname>" in got and "PT4H" in got
    # Answered though nothing is set, and empty.
    assert "subscribed-strip-todos" in got and "calendar-color" in got

    # The same collection for a client that wants the events.
    got = props(home, "pin-sub", *names, "d:current-user-privilege-set", "d:sync-token", **CACHED)
    assert "<calendar/>" in got and "<subscribed/>" not in got and "<source>" not in got
    assert "<read/>" in got and "<write-content/>" not in got
    assert "<sync-token>" in got

    obj = f"{home.url}/pin-sub/new.ics"
    ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:x\r\nBEGIN:VEVENT\r\nUID:new\r\n" \
          "DTSTAMP:20260101T000000Z\r\nDTSTART:20260101T000000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    for headers in ({}, CACHED):
        r = home.put(obj, data=ics, headers={"Content-Type": "text/calendar", **headers})
        assert r.status_code == 403, "read-only"
    assert home.get(obj).status_code == 404

    r = home.request("PROPPATCH", f"{home.url}/pin-sub/", headers=XML, data=(
        f"<d:propertyupdate {NS}><d:set><d:prop><d:displayname>Renamed</d:displayname>"
        "<a:refreshrate>P1W</a:refreshrate><cs:subscribed-strip-todos/>"
        f"{source('https://feed.invalid/y.ics')}</d:prop></d:set></d:propertyupdate>"))
    assert r.status_code == 207 and "200 OK" in r.text and "403" not in r.text
    got = props(home, "pin-sub", *names)
    assert "Renamed" in got and "P1W" in got and "y.ics" in got

    assert home.delete(f"{home.url}/pin-sub/").status_code == 204
    assert home.request("PROPFIND", f"{home.url}/pin-sub/", headers={"Depth": "0"}).status_code == 404


class Feed(http.server.BaseHTTPRequestHandler):
    events: dict[str, str] = {}
    status = 200
    asked = 0

    def do_GET(self):
        Feed.asked += 1
        if self.path == "/moved.ics":
            self.send_response(302)
            self.send_header("Location", "/feed.ics")
            self.end_headers()
            return
        self.send_response(Feed.status)
        self.end_headers()
        body = ["BEGIN:VCALENDAR", "VERSION:2.0", "PRODID:-//Feed//EN"]
        for uid, summary in Feed.events.items():
            body += ["BEGIN:VEVENT", f"UID:{uid}", "DTSTAMP:20260101T000000Z", "DTSTART:20260310T090000Z",
                     "DTEND:20260310T100000Z", f"SUMMARY:{summary}", "BEGIN:VALARM", "ACTION:DISPLAY",
                     "DESCRIPTION:x", "TRIGGER:-PT5M", "END:VALARM", "END:VEVENT"]
        self.wfile.write("\r\n".join([*body, "END:VCALENDAR", ""]).encode())

    def log_message(self, *_):
        pass


def test_the_events_of_a_feed(home, target):
    """The reference refuses local addresses and fetches in its cron job;
    what it makes of a feed was measured by hand."""
    if target["target"] == "nextcloud":
        pytest.skip("the reference does not fetch from this machine")
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Feed)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    feed = f"http://127.0.0.1:{server.server_port}/moved.ics"

    def events():
        r = home.request("REPORT", f"{home.url}/pin-feed/", headers={"Depth": "1", **XML, **CACHED}, data=(
            f"<c:calendar-query {NS}><d:prop><c:calendar-data/></d:prop><c:filter>"
            '<c:comp-filter name="VCALENDAR"/></c:filter></c:calendar-query>'))
        assert r.status_code == 207, r.text
        assert "VALARM" not in r.text, "alarms of others are not wanted"
        return sorted(re.findall(r"SUMMARY:(\w+)", r.text))

    def eventually(want):
        deadline = time.time() + 20
        while (got := events()) != want and time.time() < deadline:
            time.sleep(0.3)
        assert got == want

    def refresh():
        """Writing the source asks for a refresh."""
        asked = Feed.asked
        home.request("PROPPATCH", f"{home.url}/pin-feed/", headers=XML, data=(
            f"<d:propertyupdate {NS}><d:set><d:prop>{source(feed)}</d:prop></d:set></d:propertyupdate>"))
        deadline = time.time() + 45
        while Feed.asked < asked + 2 and time.time() < deadline:
            time.sleep(0.1)
        assert Feed.asked >= asked + 2

    try:
        Feed.events = {"one": "First", "two": "Second"}
        assert mkcol(home, "pin-feed", "<cs:subscribed/>", source(feed)) == 201
        eventually(["First", "Second"])
        # Who fetches the feed itself is not given the events as well.
        r = home.request("REPORT", f"{home.url}/pin-feed/", headers={"Depth": "1", **XML}, data=(
            f"<c:calendar-query {NS}><d:prop><c:calendar-data/></d:prop><c:filter>"
            '<c:comp-filter name="VCALENDAR"/></c:filter></c:calendar-query>'))
        assert (r.status_code, "SUMMARY" in r.text) == (207, False)

        Feed.events = {"two": "Changed", "three": "Third"}
        refresh()
        eventually(["Changed", "Third"])

        # A server in trouble does not empty the calendar.
        Feed.status = 500
        refresh()
        time.sleep(0.5)
        assert events() == ["Changed", "Third"]
    finally:
        Feed.status = 200
        server.shutdown()
