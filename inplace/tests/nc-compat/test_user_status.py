"""Online status works like Nextcloud's user_status app.

The desktop client's tray menu and the phones' account screen set it and
send a heartbeat while running. Regression it would catch: the API
answered 404, so the status menu failed and a status set on Nextcloud was
gone (decision ``nc-user-status.md``). Runs against the reference too.
"""

from __future__ import annotations

import time

import requests

OCS = {"OCS-APIRequest": "true"}
API = "/ocs/v2.php/apps/user_status/api/v1"


def _session(target, uid):
    cred = target["users"][uid]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    s.headers.update(OCS)
    s.params = {"format": "json"}
    return s


def _ocs(r):
    o = r.json()["ocs"]
    return o["meta"]["statuscode"], o["meta"]["message"], o["data"]


def test_status_and_messages(target):
    base = target["base_url"]
    bob, alice = _session(target, "bob"), _session(target, "Alice")
    bob_uid = target["users"]["bob"]["login"]

    # Start from an automatic status, whatever an earlier run left.
    bob.delete(f"{base}{API}/user_status/message")
    assert bob.put(f"{base}{API}/user_status/status", data={"statusType": "online"}).status_code == 200

    code, _, d = _ocs(bob.put(f"{base}{API}/heartbeat", data={"status": "online"}))
    assert code == 200 and d["status"] == "online" and d["userId"] == bob_uid
    assert bob.put(f"{base}{API}/heartbeat", data={"status": "dnd"}).status_code == 400

    code, msg, _ = _ocs(bob.put(f"{base}{API}/user_status/status", data={"statusType": "bogus"}))
    assert (code, msg) == (400, 'Status-type "bogus" is not supported')
    code, _, d = _ocs(bob.put(f"{base}{API}/user_status/status", data={"statusType": "dnd"}))
    assert (d["status"], d["statusIsUserDefined"]) == ("dnd", True)
    # A chosen do-not-disturb outlasts the heartbeat.
    assert bob.put(f"{base}{API}/heartbeat", data={"status": "online"}).status_code == 204

    later = int(time.time()) + 3600
    code, _, d = _ocs(bob.put(f"{base}{API}/user_status/message/custom",
                              data={"statusIcon": "🏖", "message": "Urlaub", "clearAt": later}))
    assert (d["message"], d["icon"], d["clearAt"], d["messageIsPredefined"]) == ("Urlaub", "🏖", later, False)
    code, msg, _ = _ocs(bob.put(f"{base}{API}/user_status/message/custom",
                                data={"message": "x", "clearAt": 1000}))
    assert (code, msg) == (400, "ClearAt is in the past")
    code, msg, _ = _ocs(bob.put(f"{base}{API}/user_status/message/custom", data={"message": "x" * 81}))
    assert (code, msg) == (400, "Message is longer than supported length of 80 characters")

    code, _, d = _ocs(bob.put(f"{base}{API}/user_status/message/predefined",
                              data={"messageId": "meeting", "clearAt": later}))
    assert (d["messageId"], d["messageIsPredefined"], d["message"]) == ("meeting", True, None)
    # Reading it back spells it out: the clients show what this answers.
    # Regression it would catch: the message was empty there, too.
    code, _, d = _ocs(bob.get(f"{base}{API}/user_status"))
    assert (d["messageId"], d["message"], d["icon"]) == ("meeting", "In a meeting", "📅")
    code, msg, _ = _ocs(bob.put(f"{base}{API}/user_status/message/predefined", data={"messageId": "nope"}))
    assert (code, msg) == (400, 'Message-Id "nope" is not supported')

    # Others see the predefined message spelled out.
    code, _, d = _ocs(alice.get(f"{base}{API}/statuses/{bob_uid}"))
    assert (d["status"], d["message"], d["icon"]) == ("dnd", "In a meeting", "📅")
    assert bob_uid in [s["userId"] for s in _ocs(alice.get(f"{base}{API}/statuses"))[2]]

    # Invisible reads as offline to others.
    bob.put(f"{base}{API}/user_status/status", data={"statusType": "invisible"})
    assert _ocs(alice.get(f"{base}{API}/statuses/{bob_uid}"))[2]["status"] == "offline"
    assert _ocs(bob.get(f"{base}{API}/user_status"))[2]["status"] == "invisible"

    code, _, d = _ocs(bob.delete(f"{base}{API}/user_status/message"))
    assert (code, d) == (200, [])
    d = _ocs(bob.get(f"{base}{API}/user_status"))[2]
    assert (d["message"], d["messageId"], d["clearAt"]) == (None, None, None)

    code, msg, _ = _ocs(bob.get(f"{base}{API}/statuses/nobody-at-all"))
    assert (code, msg) == (404, "No status for the requested userId")
    bob.put(f"{base}{API}/user_status/status", data={"statusType": "online"})


def test_predefined_statuses(target):
    s = _session(target, "bob")
    _, _, d = _ocs(s.get(f"{target['base_url']}{API}/predefined_statuses"))
    assert [p["id"] for p in d] == [
        "meeting", "commuting", "be-right-back", "remote-work", "sick-leave", "vacationing"]
    assert d[0] == {"id": "meeting", "icon": "📅", "message": "In a meeting",
                    "clearAt": {"type": "period", "time": 3600}}
