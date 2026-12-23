"""Calendar objects and cards keep the name the client gave them
(decision ``nc-dav-object-names.md``).

Regression it would catch: upstream filed every object as ``<UID>.ics`` /
``<UID>.vcf``, so an object PUT as ``<random>.ics`` (Thunderbird, iOS,
DAVx5) was 404 by that name, could not be deleted, and reappeared under the
UID's name on the next sync — a duplicate. Pinned on both targets.
"""

from __future__ import annotations

import re
import uuid

import pytest
import requests


def _session(target):
    u = target["users"]["Alice"]
    s = requests.Session()
    s.auth = (u["login"], u["app_password"])
    return s, u["login"]


def _hrefs(text):
    return re.findall(r"<\w+:href>([^<]+)</\w+:href>", text)


CASES = {
    "vevent": ("calendars/{uid}/personal/", "text/calendar",
               "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//t//EN\r\nBEGIN:VEVENT\r\nUID:{u}\r\n"
               "DTSTAMP:20260101T000000Z\r\nDTSTART:20270101T100000Z\r\nDTEND:20270101T110000Z\r\n"
               "SUMMARY:named\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n", ".ics",
               '<c:calendar-multiget xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">'
               '<d:prop><d:getetag/><c:calendar-data/></d:prop><d:href>{href}</d:href></c:calendar-multiget>'),
    # Nextcloud's personal calendar takes events only; tasks get their own.
    "vtodo": ("calendars/{uid}/tasks-names/", "text/calendar",
              "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//t//EN\r\nBEGIN:VTODO\r\nUID:{u}\r\n"
              "DTSTAMP:20260101T000000Z\r\nSUMMARY:named\r\nEND:VTODO\r\nEND:VCALENDAR\r\n", ".ics",
              '<c:calendar-multiget xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">'
              '<d:prop><d:getetag/><c:calendar-data/></d:prop><d:href>{href}</d:href></c:calendar-multiget>'),
    "vcard": ("addressbooks/users/{uid}/contacts/", "text/vcard",
              "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{u}\r\nFN:Named Card\r\nN:Card;Named;;;\r\nEND:VCARD\r\n", ".vcf",
              '<c:addressbook-multiget xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:carddav">'
              '<d:prop><d:getetag/><c:address-data/></d:prop><d:href>{href}</d:href></c:addressbook-multiget>'),
}


@pytest.mark.parametrize("kind", sorted(CASES))
def test_an_object_keeps_its_name(target, kind):
    s, uid = _session(target)
    coll, ctype, body, ext, multiget = CASES[kind]
    coll_href = f"/remote.php/dav/{coll.format(uid=uid)}"
    tag = uuid.uuid4().hex[:8]
    the_uid = f"uid-{kind}-{tag}"
    name = f"Client Name {tag}{ext}"
    href = coll_href + requests.utils.quote(name)
    url = target["base_url"] + href
    if kind == "vtodo":
        s.request("MKCALENDAR", target["base_url"] + coll_href, data=(
            '<c:mkcalendar xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:set><d:prop>'
            '<c:supported-calendar-component-set><c:comp name="VTODO"/></c:supported-calendar-component-set>'
            '</d:prop></d:set></c:mkcalendar>'))
    r = s.put(url, data=body.format(u=the_uid), headers={"Content-Type": ctype})
    assert r.status_code == 201, r.text
    try:
        r = s.get(url)
        assert r.status_code == 200 and the_uid in r.text, (r.status_code, r.text[:200])

        r = s.request("PROPFIND", target["base_url"] + coll_href, headers={"Depth": "1"})
        listed = [requests.utils.unquote(h) for h in _hrefs(r.text)]
        assert coll_href + name in listed, listed
        assert coll_href + the_uid + ext not in listed, listed

        r = s.request("REPORT", target["base_url"] + coll_href, headers={"Depth": "1"},
                      data=multiget.format(href=href))
        assert r.status_code == 207 and the_uid in r.text, r.text[:300]
        assert [requests.utils.unquote(h) for h in _hrefs(r.text)] == [coll_href + name]

        assert s.delete(url).status_code == 204
        assert s.get(url).status_code == 404
    finally:
        s.delete(url)
        if kind == "vtodo":
            s.delete(target["base_url"] + coll_href)
