"""App passwords reach the caller's own notifications, as in Nextcloud.

Regression it caught: upstream declares the Nextcloud notifications
endpoints with the `account` scope, which app passwords never carry, so
the desktop tray and the Android push setup got 403 where Nextcloud
answers 200. The person decided that Nextcloud's behaviour wins here
(decision nc-notifications-for-app-passwords).
"""

from __future__ import annotations

import requests

OCS = "/ocs/v2.php/apps/notifications/api/v2"


def test_app_password_lists_notifications(target):
    for uid, cred in target["users"].items():
        s = requests.Session()
        s.auth = (cred["login"], cred["app_password"])
        s.headers.update({"OCS-APIRequest": "true", "Accept": "application/json"})
        r = s.get(f"{target['base_url']}{OCS}/notifications", params={"format": "json"})
        assert r.status_code == 200, (uid, r.status_code)
        assert r.json()["ocs"]["meta"]["statuscode"] == 200


def test_push_registration_is_not_refused_by_scope(target):
    uid, cred = next(iter(target["users"].items()))
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    s.headers.update({"OCS-APIRequest": "true", "Accept": "application/json"})
    r = s.post(f"{target['base_url']}{OCS}/push", params={"format": "json"}, data={})
    # Whatever the handler makes of an empty registration, the scope gate
    # must not be what answers.
    assert r.status_code != 403, (uid, r.text)
