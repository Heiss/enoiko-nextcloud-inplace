"""Searching in a calendar (`calendar-query`), as in Nextcloud.

Regression it would catch: Enoiko looked at the kind of component and the
time range only. A program looking for one UID got the whole calendar, and
took the first event for the one it wanted. Runs against the reference too.
(With a time range Nextcloud passes over the filters beside it; Enoiko does
not, so no case here has both and differs.)
"""

from __future__ import annotations

import re
import uuid

import pytest
import requests

EVENTS = {
    "a": "DTSTART:20370110T100000Z\r\nSUMMARY:Foo Bar\r\nLOCATION:Hall\r\nCATEGORIES:x,y\r\n",
    "b": "DTSTART:20370111T100000Z\r\nSUMMARY:foo baz\r\n"
         "ATTENDEE;PARTSTAT=ACCEPTED:mailto:q@example.org\r\n"
         "ATTENDEE;PARTSTAT=DECLINED:mailto:r@example.org\r\n",
    "c": "DTSTART:20370112T100000Z\r\nSUMMARY:Ünal\r\nRRULE:FREQ=DAILY;COUNT=3\r\n",
}
NONE = "<c:is-not-defined/>"
RANGE = '<c:time-range start="20370111T000000Z" end="20370112T000000Z"/>'
OCTET, UNICODE = ' collation="i;octet"', ' collation="i;unicode-casemap"'
NOT = ' negate-condition="yes"'


def prop(name, inner=""):
    return f'<c:prop-filter name="{name}">{inner}</c:prop-filter>'


def text(value, more=""):
    return f"<c:text-match{more}>{value}</c:text-match>"


def param(name, inner=""):
    return f'<c:param-filter name="{name}">{inner}</c:param-filter>'


@pytest.fixture(scope="module")
def search(target):
    cred = target["users"]["Alice"]
    auth = (cred["login"], cred["app_password"])
    home = f"{target['base_url']}/remote.php/dav/calendars/Alice/personal/"
    key = uuid.uuid4().hex[:8]
    for name, lines in EVENTS.items():
        r = requests.put(f"{home}{key}{name}.ics", auth=auth, data=(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:x\r\nBEGIN:VEVENT\r\n"
            f"UID:{key}{name}\r\nDTSTAMP:20261223T100000Z\r\n{lines}"
            "END:VEVENT\r\nEND:VCALENDAR\r\n").encode())
        assert r.status_code == 201, r.text

    def ask(inner, component="VEVENT", outer=""):
        r = requests.request("REPORT", home, auth=auth, headers={"Depth": "1"}, data=(
            '<c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop>'
            f'<d:getetag/></d:prop><c:filter><c:comp-filter name="VCALENDAR">{outer}<c:comp-filter'
            f' name="{component}">{inner.replace("KEY", key)}</c:comp-filter></c:comp-filter>'
            "</c:filter></c:calendar-query>").encode())
        return r.status_code, "".join(sorted(re.findall(rf"{key}(\w)\.ics<", r.text)))

    yield ask
    for name in EVENTS:
        requests.delete(f"{home}{key}{name}.ics", auth=auth)


@pytest.mark.parametrize("inner, found", [
    ("", "abc"),
    (prop("UID", text("KEYa")), "a"),
    (prop("UID", text("KEY")), "abc"),
    (prop("UID", text("KEYA", OCTET)), ""),
    (prop("SUMMARY", text("FOO")), "ab"),
    (prop("summary", text("Foo", OCTET)), "a"),
    (prop("SUMMARY", text("ünal")), ""),
    (prop("SUMMARY", text("ünal", UNICODE)), "c"),
    (prop("SUMMARY", text("foo", NOT)), "c"),
    (prop("LOCATION", text("foo", NOT)), "a"),
    (prop("LOCATION"), "a"),
    (prop("LOCATION", NONE), "bc"),
    (prop("SUMMARY", text("foo")) + prop("LOCATION"), "a"),
    (prop("CATEGORIES", text("y")), "a"),
    (prop("RRULE"), "c"),
    (prop("ATTENDEE", param("PARTSTAT", text("declined"))), "b"),
    (prop("ATTENDEE", text("q@") + param("PARTSTAT", text("declined"))), ""),
    (prop("ATTENDEE", param("CN")), ""),
    (prop("ATTENDEE", param("CN", NONE)), "b"),
    (RANGE, "b"),
    (RANGE + prop("SUMMARY", text("foo")), "b"),
    ('<c:comp-filter name="VALARM"/>', ""),
    (f'<c:comp-filter name="VALARM">{NONE}</c:comp-filter>', "abc"),
])
def test_what_a_search_finds(search, inner, found):
    assert search(inner) == (207, found)


def test_searching_for_what_is_not_there(search):
    assert search(NONE) == (207, "")
    assert search("", component="VTODO") == (207, "")
    assert search(prop("SUMMARY", text("foo", ' collation="i;nope"')))[0] == 400
