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
import uuid

import pytest
import requests

from test_share_mounts import _token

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
    # Nextcloud keeps a recipient's settings when the calendar is deleted.
    s.name = f"pin-settings-{uuid.uuid4().hex[:6]}"
    s.cal = f"{s.url}/calendars/{UID}/{s.name}/"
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


def share_with_bob(dav, target):
    """As a Nextcloud client does; on Enoiko its own pages share calendars."""
    if target.get("target") != "enoiko":
        r = dav.post(dav.cal, headers=XML, data=(
            f"<o:share {NS}><o:set><d:href>principal:principals/users/bob</d:href></o:set></o:share>"))
        assert r.status_code == 200, r.text
        return
    base, who = target["base_url"], requests.get(
        f"{target['base_url']}/api/auth/me", headers=_token(target, "bob")).json()["full"]["user"]["id"]
    h = _token(target, UID)
    found = requests.get(f"{base}/api/calendars", headers=h).json()
    calendar = next(c["id"] for c in found if c["name"] == dav.name)
    r = requests.post(f"{base}/api/grants", headers=h, json={
        "subject": {"type": "user", "id": who}, "resource": {"type": "calendar", "id": calendar}, "role": "viewer"})
    assert r.status_code in (200, 201), r.text


def test_a_recipients_settings_are_their_own(dav, target):
    """Regression: a calendar shared with somebody counted as busy for them,
    so other people's events filled their free/busy time."""
    patch(dav, "set", "<o:calendar-enabled>0</o:calendar-enabled><a:calendar-order>7</a:calendar-order>")
    share_with_bob(dav, target)
    bob = requests.Session()
    bob.auth = (target["users"]["bob"]["login"], target["users"]["bob"]["app_password"])
    bob.cal = f"{dav.url}/calendars/bob/{dav.name}_shared_by_{UID}/"
    got = answered(bob)
    assert "<calendar-order>7</calendar-order>" in got and "<transparent/>" in got
    assert "calendar-enabled" not in got

    patch(bob, "set", "<c:schedule-calendar-transp><c:opaque/></c:schedule-calendar-transp>")
    got = answered(bob)
    assert "<calendar-order>7</calendar-order>" in got and "<opaque/>" in got

    # The phone is not told: Nextcloud announces shared files only.
    r = bob.get(f"{target['base_url']}/ocs/v2.php/apps/notifications/api/v2/notifications?format=json",
                headers={"OCS-APIRequest": "true"})
    assert dav.name not in r.text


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
