"""A calendar object comes back with the VCALENDAR header its client sent.

Regression it caught: upstream stores the components and wraps them in
its own header, so every client read back
``PRODID:-//Enoiko//NONSGML Calendar//EN`` and lost its ``X-WR-*``
lines, where Nextcloud returns the object as sent (scenario
``caldav.event-roundtrip``). This pins GET, a calendar-multiget REPORT
with two objects of different headers, an update and a delete.
"""

from __future__ import annotations

import requests

UID = "Alice"


def _event(uid: str, prodid: str, extra: str = "") -> str:
    return ("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:" + prodid + "\r\n" + extra +
            "BEGIN:VEVENT\r\nUID:" + uid + "\r\nDTSTAMP:20260101T000000Z\r\n"
            "DTSTART:20260105T100000Z\r\nDTEND:20260105T110000Z\r\nSUMMARY:pin\r\n"
            "END:VEVENT\r\nEND:VCALENDAR\r\n")


def test_header_round_trip(target):
    cred = target["users"][UID]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    cal = f"{target['base_url']}/remote.php/dav/calendars/{UID}/personal"
    ics = {"Content-Type": "text/calendar; charset=utf-8"}
    a, b = f"{cal}/pin-hdr-a.ics", f"{cal}/pin-hdr-b.ics"
    try:
        assert s.put(a, data=_event("pin-hdr-a", "-//Pin A//EN", "X-WR-CALNAME:Home\r\n"),
                     headers=ics).status_code in (201, 204)
        assert s.put(b, data=_event("pin-hdr-b", "-//Pin B//EN"), headers=ics).status_code in (201, 204)

        body = s.get(a).text
        assert "PRODID:-//Pin A//EN" in body and "X-WR-CALNAME:Home" in body
        assert "Enoiko" not in body

        report = ('<c:calendar-multiget xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">'
                  '<d:prop><c:calendar-data/></d:prop>'
                  f'<d:href>/remote.php/dav/calendars/{UID}/personal/pin-hdr-a.ics</d:href>'
                  f'<d:href>/remote.php/dav/calendars/{UID}/personal/pin-hdr-b.ics</d:href>'
                  '</c:calendar-multiget>')
        r = s.request("REPORT", cal + "/", data=report, headers={"Depth": "1"})
        assert r.status_code == 207
        assert "-//Pin A//EN" in r.text and "-//Pin B//EN" in r.text and "Enoiko" not in r.text

        # A later write replaces the header.
        assert s.put(a, data=_event("pin-hdr-a", "-//Pin A2//EN"), headers=ics).status_code == 204
        body = s.get(a).text
        assert "PRODID:-//Pin A2//EN" in body and "X-WR-CALNAME" not in body
    finally:
        s.delete(a)
        s.delete(b)
    assert s.get(a).status_code == 404
