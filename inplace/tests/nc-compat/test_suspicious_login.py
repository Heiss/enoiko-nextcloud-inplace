"""Suspicious sign-ins, Nextcloud's ``suspicious_login`` app (decision
``nc-suspicious-login.md``).

Regression it would catch: upstream Enoiko never tells an account about a
sign-in from an unusual place, so the warning people had on Nextcloud
was gone after the move. Pinned on Enoiko only: the reference judges
with a model it trains over weeks of real sign-ins, which a test cannot
provide. The notification's shape was measured on the reference and is
pinned in ``src/inplace/notifications.rs``; this test pins the whole
path: history, the judgement, the notification (hidden from the
suspicious address), the mail and Nextcloud's duplicate rule.
"""

from __future__ import annotations

import os
import shlex
import subprocess
import time
import uuid

import pytest
import requests

OCS = {"OCS-APIRequest": "true"}
PASSWORD = "Susp-Login-7351!x"
HOME, AWAY = "198.51.100.7", "203.0.113.9"
LIST = "/ocs/v2.php/apps/notifications/api/v2/notifications"


def _psql(sql: str) -> str:
    cmd = os.environ["NC_COMPAT_PSQL"]
    r = subprocess.run([*shlex.split(cmd), "-v", "ON_ERROR_STOP=1", "-qtA"], input=sql,
                       capture_output=True, text=True, check=True)
    return r.stdout.strip()


def _login(base, uid, ip, password=PASSWORD):
    r = requests.post(f"{base}/api/auth/login", json={"username": uid, "password": password},
                      headers={"X-Forwarded-For": ip})
    assert r.status_code == 200, r.text
    return r.json()["access_token"]


def _warnings(base, uid, secret, ip):
    r = requests.get(f"{base}{LIST}", params={"format": "json"}, auth=(uid, secret),
                     headers={**OCS, "X-Forwarded-For": ip})
    assert r.status_code == 200, r.text
    return [n for n in r.json()["ocs"]["data"] if n["app"] == "suspicious_login"]


def _settle():
    # The queue is drained every few seconds.
    time.sleep(5)


def test_unusual_sign_in_is_reported_once(target):
    if target.get("target") != "enoiko":
        pytest.skip("the reference judges with a model trained on weeks of sign-ins")
    if not os.environ.get("NC_COMPAT_PSQL"):
        pytest.skip("needs NC_COMPAT_PSQL (set by run.sh)")
    base, a = target["base_url"], target["users"]["admin"]
    uid = f"susp{uuid.uuid4().hex[:8]}"
    email = f"{uid}@example.org"
    prov = requests.Session()
    prov.auth = (a["login"], a["password"])
    prov.headers.update(OCS)
    r = prov.post(f"{base}/ocs/v2.php/cloud/users", params={"format": "json"},
                  data={"userid": uid, "password": PASSWORD, "email": email})
    assert r.status_code == 200, r.text
    try:
        token = _login(base, uid, HOME)
        r = requests.post(f"{base}/api/auth/app-passwords",
                          headers={"Authorization": f"Bearer {token}"},
                          json={"label": "nc-compat", "scopes": "enoiko:files:rw"})
        assert r.status_code in (200, 201), r.text
        secret = r.json()["password"]
        _settle()

        # A week-old history is what Nextcloud's model needs before it
        # judges anything; before that, even a new network is let be.
        _login(base, uid, AWAY)
        _settle()
        assert _warnings(base, uid, secret, HOME) == []

        _psql(f"""UPDATE inplace.nc_login_addresses SET seen_at = now() - interval '20 days'
                   WHERE user_id = (SELECT id FROM auth.users WHERE username = '{uid}')
                     AND ip = '{HOME}';
                  DELETE FROM inplace.nc_login_addresses
                   WHERE user_id = (SELECT id FROM auth.users WHERE username = '{uid}')
                     AND ip = '{AWAY}';
                  UPDATE auth.sessions SET created_ip = '{HOME}', last_seen_ip = '{HOME}',
                         created_at = now() - interval '20 days',
                         last_seen_at = now() - interval '20 days'
                   WHERE user_id = (SELECT id FROM auth.users WHERE username = '{uid}');""")

        # Same /16 as the learnt history: the provider's next address.
        _login(base, uid, "198.51.3.4")
        _settle()
        assert _warnings(base, uid, secret, HOME) == []

        _login(base, uid, AWAY)
        _settle()
        seen = _warnings(base, uid, secret, HOME)
        assert len(seen) == 1, seen
        n = seen[0]
        assert n["subject"] == "New login detected"
        assert n["object_type"] == "ip" and n["object_id"] == AWAY
        assert f"The IP address {AWAY} was classified as suspicious" in n["message"]
        assert n["actions"][0]["link"] == f"https://iplookup.flagfox.net/?ip={AWAY}"
        # Not shown to whoever is at the suspicious address.
        assert _warnings(base, uid, secret, AWAY) == []

        h = {"Authorization": f"Bearer {_login(base, a['login'], HOME, a['password'])}"}
        r = requests.get(f"{base}/api/admin/smtp/test/captured", params={"to": email}, headers=h)
        assert r.status_code == 200, r.text
        assert "New login location detected" in r.text and AWAY in r.text

        # The same address again within a week: recorded, not reported.
        _login(base, uid, AWAY)
        _settle()
        assert len(_warnings(base, uid, secret, HOME)) == 1
        states = _psql(f"""SELECT string_agg(notification_state::text, ',' ORDER BY id)
                             FROM inplace.nc_suspicious_logins
                            WHERE user_id = (SELECT id FROM auth.users WHERE username = '{uid}')""")
        assert states == "1,2", states
    finally:
        prov.delete(f"{base}/ocs/v2.php/cloud/users/{uid}", params={"format": "json"})
