"""File reminders, and the notification each of them ends in.

Gap it closes: Enoiko had no file reminders, and its Nextcloud
notification list was always empty, so the clients never showed a thing.
Every answer here was measured on the reference; the tests pass on both.
"""

from __future__ import annotations

import datetime as dt
import re
import time

import pytest
import requests

UID = "Alice"
API = "/ocs/v2.php/apps/files_reminders/api/v1"
NOTIFICATIONS = "/ocs/v2.php/apps/notifications/api/v2/notifications"


@pytest.fixture
def alice(target):
    cred = target["users"][UID]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    s.headers.update({"OCS-APIRequest": "true", "Accept": "application/json"})
    s.base = target["base_url"]
    s.dav = f"{s.base}/remote.php/dav/files/{cred['login']}"
    return s


@pytest.fixture
def file(alice):
    """path → file id, of things that are removed again."""
    made = []

    def make(name, folder=False):
        url = f"{alice.dav}/{name}"
        alice.delete(url)
        r = alice.request("MKCOL", url) if folder else alice.put(url, data=b"x")
        assert r.status_code == 201
        made.append(url)
        r = alice.request("PROPFIND", url, headers={"Depth": "0"}, data=(
            '<d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">'
            "<d:prop><oc:fileid/></d:prop></d:propfind>"))
        return int(re.search(r"fileid>(\d+)<", r.text).group(1))

    yield make
    for url in made:
        alice.delete(url)


def data(r):
    return r.json()["ocs"]["data"]


def set_due(s, fileid, due):
    return s.put(f"{s.base}{API}/{fileid}", json={"dueDate": due})


def test_a_reminder_is_set_changed_and_removed(alice, file, target):
    for fileid in (file("pin-rem.txt"), file("pin-rem-folder", folder=True)):
        url = f"{alice.base}{API}/{fileid}"
        assert data(alice.get(url)) == {"dueDate": None}
        assert alice.delete(url).status_code == 404

        r = set_due(alice, fileid, "2099-01-02T03:04:05+02:00")
        assert (r.status_code, data(r)) == (201, [])
        assert data(alice.get(url)) == {"dueDate": "2099-01-02T01:04:05+00:00"}
        assert set_due(alice, fileid, "2098-01-02T03:04:05Z").status_code == 200
        # The reference says 200 and keeps the old date; Enoiko takes the new
        # one (decision nc-file-reminders).
        if target["target"] != "nextcloud":
            assert data(alice.get(url)) == {"dueDate": "2098-01-02T03:04:05+00:00"}

        assert alice.delete(url).status_code == 200
        assert data(alice.get(url)) == {"dueDate": None}


def test_what_is_refused(alice, file, target):
    fileid = file("pin-rem.txt")
    assert set_due(alice, fileid, "2001-01-01T00:00:00Z").status_code == 400
    assert set_due(alice, fileid, "not a date").status_code == 400
    assert alice.put(f"{alice.base}{API}/{fileid}", json={}).status_code == 400
    assert set_due(alice, 999999999, "2099-01-01T00:00:00Z").status_code == 404
    assert data(alice.get(f"{alice.base}{API}/999999999")) == {"dueDate": None}

    # Somebody else's file is like one that does not exist.
    bob = target["users"]["bob"]
    r = requests.put(f"{alice.base}{API}/{fileid}", json={"dueDate": "2099-01-01T00:00:00Z"},
                     auth=(bob["login"], bob["app_password"]), headers=dict(alice.headers))
    assert r.status_code == 404


def test_notification_endpoints_without_a_match(alice):
    url = f"{alice.base}{NOTIFICATIONS}"
    r = alice.get(f"{url}/999999999")
    assert (r.status_code, data(r)) == (404, None)
    assert alice.delete(f"{url}/999999999").status_code == 200
    r = alice.post(f"{url}/exists", json={"ids": [999999999]})
    assert (r.status_code, data(r)) == (200, [])


def test_a_due_reminder_becomes_a_notification(alice, file, target):
    if target["target"] == "nextcloud":
        pytest.skip("the reference sends reminders from its cron job, which does not run here")
    gone, fileid = file("pin-rem-gone.txt"), file("pin-rem-due.txt")
    due = (dt.datetime.now(dt.timezone.utc) + dt.timedelta(seconds=3)).isoformat(timespec="seconds")
    assert set_due(alice, gone, due).status_code == 201
    assert set_due(alice, fileid, due).status_code == 201
    alice.delete(f"{alice.dav}/pin-rem-gone.txt")

    url = f"{alice.base}{NOTIFICATIONS}"
    deadline = time.time() + 60
    while True:
        r = alice.get(url)
        # Alice may have others, of shares for example.
        reminders = [n for n in data(r) if n["app"] == "files_reminders"]
        got = [n for n in reminders if n["subjectRichParameters"]["name"]["id"] == str(fileid)]
        if got or time.time() > deadline:
            break
        time.sleep(1)
    assert len(got) == 1, r.text
    n = got[0]
    assert (n["app"], n["user"], n["object_type"]) == ("files_reminders", UID, "reminder")
    assert n["subject"] == "Reminder for pin-rem-due.txt"
    assert n["subjectRich"] == "Reminder for {name}"
    assert n["subjectRichParameters"]["name"] == {
        "type": "highlight", "id": str(fileid), "name": "pin-rem-due.txt"}
    # The reference leads to /f/<id>; Enoiko to its own page for the file.
    assert n["link"].startswith(alice.base.split("://")[0]) and n["link"] == n["actions"][0]["link"]
    assert [(a["type"], a["primary"]) for a in n["actions"]] == [("WEB", True)]
    # It is sent once, and none for a file in the trash.
    assert data(alice.get(f"{alice.base}{API}/{fileid}")) == {"dueDate": None}
    assert str(gone) not in [x["subjectRichParameters"]["name"]["id"] for x in reminders]

    # Clients poll with the ETag they have.
    assert alice.get(url, headers={"If-None-Match": r.headers["ETag"]}).status_code == 304
    one = f"{url}/{n['notification_id']}"
    assert data(alice.get(one))["subject"] == n["subject"]
    assert data(alice.post(f"{url}/exists", json={"ids": [n["notification_id"]]})) == [n["notification_id"]]
    bob = target["users"]["bob"]
    r = requests.get(one, auth=(bob["login"], bob["app_password"]), headers=dict(alice.headers))
    assert r.status_code == 404, "somebody else's notification"

    assert alice.delete(one).status_code == 200
    assert alice.get(one).status_code == 404
