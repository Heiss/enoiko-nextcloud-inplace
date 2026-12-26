"""Who else an event concerns is told by the server, like on Nextcloud.

Calendar programs leave invitations to a server that says it schedules
(``calendar-auto-schedule``). Regression it would catch: Enoiko said so and
told nobody: no event in the calendars of the people invited, no mail, and
no answer back to the organizer (decision ``nc-invitations.md``). Runs
against the reference too.
"""

from __future__ import annotations

import re
import uuid

import pytest
import requests

DAV = 'xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"'
ICS = {"Content-Type": "text/calendar; charset=utf-8"}
BOB = ("ATTENDEE;CN=Bob;PARTSTAT=NEEDS-ACTION;RSVP=TRUE;ROLE=REQ-PARTICIPANT"
       ":mailto:bob@example.com\r\n")
SERIES = "RRULE:FREQ=DAILY;COUNT=5\r\n"


class Calendar:
    def __init__(self, target, uid):
        cred = target["users"][uid]
        self.http = requests.Session()
        self.http.auth = (cred["login"], cred["app_password"])
        self.base = target["base_url"]
        self.home = f"/remote.php/dav/calendars/{uid}/"

    def call(self, method, path, body=None, **headers):
        self.http.cookies.clear()
        return self.http.request(method, self.base + path, data=body, headers=headers)

    def put(self, path, text):
        r = self.call("PUT", path, text.encode(), **ICS)
        assert r.status_code in (201, 204), r.text
        return r

    def get(self, path):
        r = self.call("GET", path)
        assert r.status_code == 200, r.text
        return re.sub(r"\r?\n[ \t]", "", r.text).replace("\r\n", "\n")

    def find(self, uid):
        """The address of the event `uid` in the calendar invitations go to."""
        query = (f'<c:calendar-query {DAV}><d:prop><d:getetag/></d:prop><c:filter><c:comp-filter'
                 ' name="VCALENDAR"><c:comp-filter name="VEVENT"><c:prop-filter name="UID">'
                 f'<c:text-match collation="i;octet">{uid}</c:text-match></c:prop-filter>'
                 "</c:comp-filter></c:comp-filter></c:filter></c:calendar-query>")
        r = self.call("REPORT", f"{self.home}personal/", query, Depth="1")
        assert r.status_code == 207, r.text
        found = re.findall(r"<[dD]:href>([^<]*\.ics)<", r.text)
        return found[0] if found else None


def _event(uid, attendees=BOB, more="", day="20370110", summary="Plan"):
    return ("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//nc-compat//EN\r\nBEGIN:VEVENT\r\n"
            f"UID:{uid}\r\nDTSTAMP:20261223T100000Z\r\nDTSTART:{day}T100000Z\r\n"
            f"DTEND:{day}T110000Z\r\nSUMMARY:{summary}\r\nORGANIZER;CN=Alice:mailto:alice@example.com"
            "\r\nATTENDEE;CN=Alice;PARTSTAT=ACCEPTED;ROLE=CHAIR:mailto:alice@example.com\r\n"
            f"{attendees}{more}BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT5M\r\nDESCRIPTION:x\r\n"
            "END:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n")


def _bob(text):
    """What it says of Bob, event by event."""
    return re.findall(r"ATTENDEE[^\n]*?PARTSTAT=([A-Z-]+)[^\n]*mailto:bob@example.com", text)


@pytest.fixture
def two(target):
    alice, bob = Calendar(target, "Alice"), Calendar(target, "bob")
    uid = str(uuid.uuid4())
    path = f"{alice.home}personal/{uid}.ics"
    yield alice, bob, uid, path
    alice.call("DELETE", path)
    if theirs := bob.find(uid):
        bob.call("DELETE", theirs)


def test_an_invitation_and_its_answer(two):
    alice, bob, uid, path = two
    r = alice.put(path, _event(uid))
    # What is stored has the state of the delivery, so there is no ETag.
    assert "ETag" not in r.headers
    assert re.search(r"SCHEDULE-STATUS=1\.[12][^\n]*mailto:bob@", alice.get(path))
    theirs = bob.find(uid)
    text = bob.get(theirs)
    assert _bob(text) == ["NEEDS-ACTION"]
    assert "SUMMARY:Plan\n" in text and "VALARM" not in text and "METHOD" not in text
    bob.put(theirs, text.replace("CN=Bob;PARTSTAT=NEEDS-ACTION", "CN=Bob;PARTSTAT=ACCEPTED"))
    text = alice.get(path)
    assert _bob(text) == ["ACCEPTED"]
    assert "SCHEDULE-STATUS=2.0" in text and "VALARM" in text


def test_changes_reach_the_people_invited(two):
    alice, bob, uid, path = two
    alice.put(path, _event(uid))
    alice.put(path, _event(uid, day="20370111", more="LOCATION:Hall\r\n"))
    text = bob.get(bob.find(uid))
    assert "DTSTART:20370111T100000Z" in text and "LOCATION:Hall" in text
    # Taken off the list, they are told that it is off for them.
    alice.put(path, _event(uid, attendees="", day="20370111"))
    assert "STATUS:CANCELLED" in bob.get(bob.find(uid))
    alice.put(path, _event(uid, day="20370111"))
    assert "STATUS:CANCELLED" not in bob.get(bob.find(uid))
    alice.call("DELETE", path)
    assert "STATUS:CANCELLED" in bob.get(bob.find(uid))


def test_who_deletes_an_invitation_declines(two):
    alice, bob, uid, path = two
    alice.put(path, _event(uid))
    assert bob.call("DELETE", bob.find(uid)).status_code == 204
    assert _bob(alice.get(path)) == ["DECLINED"]


def test_a_quiet_deletion_answers_nothing(two):
    alice, bob, uid, path = two
    alice.put(path, _event(uid))
    bob.call("DELETE", bob.find(uid), **{"Schedule-Reply": "F"})
    assert _bob(alice.get(path)) == ["NEEDS-ACTION"]


def test_one_date_of_a_series_is_declined(two):
    alice, bob, uid, path = two
    alice.put(path, _event(uid, more=SERIES))
    theirs = bob.find(uid)
    text = bob.get(theirs)
    one = re.search(r"BEGIN:VEVENT\n.*?END:VEVENT\n", text, re.S)[0]
    one = (one.replace(SERIES.replace("\r\n", "\n"), "RECURRENCE-ID:20370112T100000Z\n")
           .replace("20370110T1", "20370112T1").replace("NEEDS-ACTION", "DECLINED"))
    bob.put(theirs, text.replace("END:VCALENDAR", one + "END:VCALENDAR").replace("\n", "\r\n"))
    text = alice.get(path)
    assert sorted(_bob(text)) == ["DECLINED", "NEEDS-ACTION"]
    assert "RECURRENCE-ID:20370112T100000Z" in text and "DTEND:20370112T110000Z" in text


@pytest.mark.parametrize("change", [
    # The calendar program tells them itself.
    lambda t: t.replace("CN=Bob;", "CN=Bob;SCHEDULE-AGENT=CLIENT;"),
    # Somebody else's event, to whose list the caller does not write.
    lambda t: t.replace("ORGANIZER;CN=Alice:mailto:alice@", "ORGANIZER;CN=Eve:mailto:eve@"),
])
def test_when_nobody_is_told(two, change):
    alice, bob, uid, path = two
    alice.put(path, change(_event(uid)))
    assert bob.find(uid) is None


def test_when_others_are_busy(two):
    alice, bob, _, _ = two
    uid = str(uuid.uuid4())
    path = f"{bob.home}personal/{uid}.ics"
    bob.put(path, re.sub(r"(ORGANIZER|ATTENDEE)[^\r]*\r\n", "", _event(uid, summary="Secret")))

    def ask(who):
        return alice.call("POST", f"{alice.home}outbox/", (
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:x\r\nMETHOD:REQUEST\r\nBEGIN:VFREEBUSY\r\n"
            "UID:fb\r\nDTSTAMP:20261223T100000Z\r\nDTSTART:20370109T000000Z\r\n"
            f"DTEND:20370112T000000Z\r\nORGANIZER:mailto:{who}@example.com\r\n"
            "ATTENDEE:mailto:bob@example.com\r\nATTENDEE:mailto:x@elsewhere.example\r\n"
            "END:VFREEBUSY\r\nEND:VCALENDAR\r\n"), **ICS)

    try:
        r = ask("alice")
        assert r.status_code == 200, r.text
        assert "FREEBUSY:20370110T100000Z/20370110T110000Z" in r.text
        assert "Secret" not in r.text
        assert re.findall(r"request-status>([\d.]+);", r.text) == ["2.0", "3.7"]
        assert ask("bob").status_code == 403
    finally:
        bob.call("DELETE", path)


def test_a_link_nobody_gave_out(target):
    base = f"{target['base_url']}/apps/dav/invitation"
    english = {"Accept-Language": "en"}
    for r in (requests.get(f"{base}/accept/nonsense", headers=english),
              requests.get(f"{base}/decline/nonsense", headers=english),
              requests.post(f"{base}/moreOptions/nonsense", data={"partStat": "ACCEPTED"},
                            headers=english)):
        assert r.status_code == 200
        assert "There was an error updating your attendance status." in r.text
    r = requests.get(f"{base}/moreOptions/nonsense", headers=english)
    assert "Are you accepting the invitation?" in r.text


def test_answering_by_the_link_in_the_mail(target, two):
    """Only Enoiko's test server hands out the mails it sent."""
    if target.get("target") != "enoiko":
        pytest.skip("the reference has no mailbox to look into")
    alice, bob, uid, path = two
    base, admin = target["base_url"], target["users"]["admin"]
    guest = f"g{uid[:8]}@elsewhere.example"
    alice.put(path, _event(uid, attendees=BOB + f"ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:{guest}\r\n"))
    token = requests.post(f"{base}/api/auth/login", json={
        "username": admin["login"], "password": admin["password"]}).json()["access_token"]
    mail = None
    for _ in range(50):
        r = requests.get(f"{base}/api/admin/smtp/test/captured", params={"to": guest},
                         headers={"Authorization": f"Bearer {token}"})
        if r.status_code == 200:
            mail = r.json()
            break
    assert mail["subject"] == "Invitation: Plan"
    links = dict(re.findall(r"invitation/(\w+)/(\w+)", mail["text_body"]))
    assert set(links) == {"accept", "decline", "moreOptions"}
    page = f"{base}/apps/dav/invitation"

    def status():
        return re.search(rf"PARTSTAT=([A-Z-]+)[^\n]*{guest}", alice.get(path))[1]

    r = requests.get(f"{page}/accept/{links['accept']}")
    assert "Your attendance was updated successfully." in r.text
    assert status() == "ACCEPTED"
    requests.post(f"{page}/moreOptions/{links['accept']}", data={"partStat": "TENTATIVE"})
    assert status() == "TENTATIVE"
    requests.post(f"{page}/moreOptions/{links['accept']}", data={"partStat": "NONSENSE"})
    assert status() == "TENTATIVE"
    alice.call("DELETE", path)
    assert "There was an error" in requests.get(f"{page}/accept/{links['accept']}").text


def test_changes_on_the_page_of_enoiko(target, two):
    """The web page saves over an API of its own, and told nobody."""
    if target.get("target") != "enoiko":
        pytest.skip("Enoiko's own page")
    alice, bob, uid, path = two
    alice.put(path, _event(uid, summary=uid))
    cred = target["users"]["Alice"]
    r = requests.post(f"{alice.base}/api/auth/login",
                      json={"username": cred["login"], "password": cred["password"]})
    page = {"Authorization": f"Bearer {r.json()['access_token']}"}
    api = f"{alice.base}/api/calendars"
    day = {"start": "2037-01-01T00:00:00Z", "end": "2037-02-01T00:00:00Z"}
    events = [e for c in requests.get(api, headers=page).json()
              for e in requests.get(f"{api}/{c['id']}/events", headers=page, params=day).json()]
    event = next(e for e in events if e["summary"] == uid)
    at = f"{api}/{event['calendar_id']}/events/"
    r = requests.put(at + event["id"], headers=page, json={
        "summary": "Plan B", "start_time": "2037-01-12T10:00:00Z", "end_time": "2037-01-12T11:00:00Z"})
    assert r.status_code == 200, r.text
    text = bob.get(bob.find(uid))
    assert "SUMMARY:Plan B\n" in text and "20370112T100000" in text
    assert requests.delete(at + r.json()["id"], headers=page).status_code == 204
    assert "STATUS:CANCELLED" in bob.get(bob.find(uid))
