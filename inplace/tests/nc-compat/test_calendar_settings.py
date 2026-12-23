"""What clients set on a calendar for themselves, and the language they are
answered in.

Gap it closes: upstream acknowledges `calendar-order`, `calendar-enabled`,
`schedule-calendar-transp` and `calendar-timezone` and forgets them, so a
hidden or sorted calendar was back in its old place; and collections were
named in English whatever the account's language. Measured on the reference;
the tests pass on both.
"""

from __future__ import annotations

import re

import pytest
import requests

UID = "Alice"
NS = ('xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav" xmlns:o="http://owncloud.org/ns" '
      'xmlns:a="http://apple.com/ns/ical/"')
XML = {"Content-Type": "application/xml; charset=utf-8"}
SETTINGS = "<o:calendar-enabled/><a:calendar-order/><c:schedule-calendar-transp/><c:calendar-timezone/>"


@pytest.fixture
def dav(target):
    cred = target["users"][UID]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    s.url = f"{target['base_url']}/remote.php/dav"
    s.cal = f"{s.url}/calendars/{UID}/pin-settings/"
    assert s.request("MKCALENDAR", s.cal).status_code == 201
    yield s
    s.delete(s.cal, headers={"X-NC-CalDAV-No-Trashbin": "1"})


def answered(s):
    """The settings with an answer, prefixes and declarations removed."""
    r = s.request("PROPFIND", s.cal, headers={"Depth": "0", **XML},
                  data=f"<d:propfind {NS}><d:prop>{SETTINGS}</d:prop></d:propfind>")
    ok = "".join(p for p in re.findall(r"<d:propstat>.*?</d:propstat>", r.text, re.S) if "200 OK" in p)
    return re.sub(r"(</?)\w+:", r"\1", re.sub(r'\sxmlns:\w+="[^"]*"', "", ok))


def patch(s, op, props):
    r = s.request("PROPPATCH", s.cal, headers=XML, data=(
        f"<d:propertyupdate {NS}><d:{op}><d:prop>{props}</d:prop></d:{op}></d:propertyupdate>"))
    assert r.status_code == 207 and "HTTP/1.1 4" not in r.text, r.text


def test_a_calendars_settings_are_kept(dav):
    got = answered(dav)
    assert "<calendar-order>0</calendar-order>" in got and "<opaque/>" in got
    assert "calendar-enabled" not in got and "calendar-timezone" not in got

    patch(dav, "set", "<o:calendar-enabled>0</o:calendar-enabled><a:calendar-order>7</a:calendar-order>"
                      "<c:schedule-calendar-transp><c:transparent/></c:schedule-calendar-transp>"
                      "<c:calendar-timezone>BEGIN:VCALENDAR</c:calendar-timezone>")
    got = answered(dav)
    for part in ("<calendar-enabled>0</calendar-enabled>", "<calendar-order>7</calendar-order>", "<transparent/>",
                 "<calendar-timezone>BEGIN:VCALENDAR</calendar-timezone>"):
        assert part in got

    # The rest stays when one of them, or the name, is changed.
    patch(dav, "set", "<d:displayname>Pin</d:displayname><o:calendar-enabled>1</o:calendar-enabled>")
    got = answered(dav)
    assert "calendar-enabled" not in got
    assert "<calendar-order>7</calendar-order>" in got and "<transparent/>" in got


@pytest.mark.parametrize("asked, language, names", [
    ("de-AT, en;q=0.5", "de", ("Persönlich", "Geburtstage von Kontakten", "Kontakte", "Konten",
                               "Zuletzt kontaktiert")),
    ("xx, zh-TW", "zh_TW", ("個人", "聯絡人生日", "聯絡人", "帳號", "最近聯絡")),
    ("xx", "en", ("Personal", "Contact birthdays", "Contacts", "Accounts", "Recently contacted")),
])
def test_nextclouds_own_collections_are_named_in_the_clients_language(dav, asked, language, names):
    lang = {"Accept-Language": asked}
    text = "".join(dav.request("PROPFIND", f"{dav.url}/{home}/{UID}/", headers={"Depth": "1", **XML, **lang},
                               data=f"<d:propfind {NS}><d:prop><d:displayname/></d:prop></d:propfind>").text
                   for home in ("calendars", "addressbooks/users"))
    shown = re.findall(r"<d:displayname>([^<]*)<", text)
    assert set(names) <= set(shown)
    r = dav.get(f"{dav.url.removesuffix('/remote.php/dav')}/ocs/v2.php/cloud/user?format=json",
                headers={"OCS-APIRequest": "true", **lang})
    assert r.json()["ocs"]["data"]["language"] == language
