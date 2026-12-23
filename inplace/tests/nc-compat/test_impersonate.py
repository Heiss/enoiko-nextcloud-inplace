"""Impersonation, Nextcloud's ``impersonate`` app (decision ``nc-impersonate.md``).

Regression it would catch: upstream Enoiko has no way for an administrator
to see an account as its owner sees it, so the impersonate app's support
workflow was gone after the move. Pinned on both targets: Nextcloud's
answers (status and message) for an unknown account, oneself and an
account that never signed in; a successful switch to another account; and
the way back to the administrator. Only the doors differ: Nextcloud's
browser session and ``/apps/impersonate/*``, Enoiko's web API and cookies.
"""

from __future__ import annotations

import uuid

import pytest
import requests

OCS = {"OCS-APIRequest": "true"}
FRESH_PASSWORD = "Imp-Fresh-7351!x"


def _enoiko(target) -> bool:
    return target.get("target") == "enoiko"


class _Nextcloud:
    def __init__(self, base, user, password):
        self.base = base
        self.s = requests.Session()
        self.s.get(f"{base}/login")
        token = self.s.get(f"{base}/csrftoken").json()["token"]
        self.s.post(f"{base}/login", data={"user": user, "password": password, "requesttoken": token,
                                           "timezone": "UTC", "timezone_offset": "0"},
                    headers={"Origin": base}, allow_redirects=False)

    def _token(self):
        return {"requesttoken": self.s.get(f"{self.base}/csrftoken").json()["token"]}

    def impersonate(self, uid):
        return self.s.post(f"{self.base}/apps/impersonate/user", data={"userId": uid},
                           headers=self._token())

    def back(self):
        return self.s.post(f"{self.base}/apps/impersonate/logout", data={"userId": ""},
                           headers=self._token())

    def whoami(self):
        r = self.s.get(f"{self.base}/ocs/v2.php/cloud/user", params={"format": "json"}, headers=OCS)
        return r.json()["ocs"]["data"]["id"]


class _Enoiko:
    def __init__(self, base, user, password):
        self.base = base
        self.s = requests.Session()
        r = self.s.post(f"{base}/api/auth/login", json={"username": user, "password": password})
        assert r.status_code == 200, r.text

    def _csrf(self):
        return {"X-CSRF-Token": self.s.cookies.get("oxicloud_csrf", "")}

    def _id(self, uid):
        # The web API names accounts by UUID; an unknown name gets a random one.
        r = self.s.get(f"{self.base}/api/admin/users", params={"limit": 500}, headers=self._csrf())
        for u in r.json().get("users", r.json() if isinstance(r.json(), list) else []):
            if u["user"]["username"].lower() == uid.lower():
                return u["user"]["id"]
        return str(uuid.uuid4())

    def impersonate(self, uid):
        return self.s.post(f"{self.base}/api/admin/nextcloud/impersonate",
                           json={"user_id": self._id(uid)}, headers=self._csrf())

    def back(self):
        return self.s.post(f"{self.base}/api/auth/nextcloud/impersonation/end", headers=self._csrf())

    def whoami(self):
        return self.s.get(f"{self.base}/api/auth/me").json()["full"]["user"]["username"]


def _admin(target):
    base, a = target["base_url"], target["users"]["admin"]
    return (_Enoiko if _enoiko(target) else _Nextcloud)(base, a["login"], a["password"])


def _message(r):
    body = r.json()
    return body.get("message") or body.get("error", {}).get("message") if isinstance(body, dict) else None


def test_refusals_match_nextcloud(target):
    base, a = target["base_url"], target["users"]["admin"]
    admin = _admin(target)
    fresh = f"imp{uuid.uuid4().hex[:8]}"
    prov = requests.Session()
    prov.auth = (a["login"], a["password"])
    prov.headers.update(OCS)
    r = prov.post(f"{base}/ocs/v2.php/cloud/users", params={"format": "json"},
                  data={"userid": fresh, "password": FRESH_PASSWORD})
    assert r.status_code == 200, r.text
    try:
        r = admin.impersonate("nobody-" + uuid.uuid4().hex[:6])
        assert (r.status_code, _message(r)) == (404, "User not found")
        r = admin.impersonate(a["login"])
        assert (r.status_code, _message(r)) == (403, "Cannot impersonate yourself")
        r = admin.impersonate(fresh)
        assert (r.status_code, _message(r)) == (
            403, "Cannot impersonate the user because it was never logged in")
        assert admin.whoami() == a["login"]
    finally:
        prov.delete(f"{base}/ocs/v2.php/cloud/users/{fresh}", params={"format": "json"})


def test_switch_and_back(target):
    a, bob = target["users"]["admin"], target["users"]["bob"]
    # bob has signed in: the suite's seeding logs every account in.
    admin = _admin(target)
    r = admin.impersonate(bob["login"])
    assert r.status_code == 200, r.text
    if not _enoiko(target):
        # Nextcloud answers 200 and switches the PHP session, but it also
        # renews the session id, which its own token check then no longer
        # finds: a scripted client is signed out (401) on the next request,
        # so the reference cannot show the switch to anyone but a browser.
        return
    assert admin.whoami() == bob["login"]
    borrowed = r.json()["access_token"]
    r = admin.back()
    assert r.status_code == 200, r.text
    assert admin.whoami() == a["login"]
    # Ending revokes the impersonation's session at once, not at expiry.
    r = requests.get(f"{target['base_url']}/api/auth/me",
                     headers={"Authorization": f"Bearer {borrowed}"})
    assert r.status_code == 401, r.text
    r = admin.back()
    assert r.status_code == 404, r.text


def test_non_admin_is_refused(target):
    base, bob, alice = target["base_url"], target["users"]["bob"], target["users"]["Alice"]
    s = (_Enoiko if _enoiko(target) else _Nextcloud)(base, bob["login"], bob["password"])
    r = s.impersonate(alice["login"]) if not _enoiko(target) else s.s.post(
        f"{base}/api/admin/nextcloud/impersonate", json={"user_id": str(uuid.uuid4())},
        headers=s._csrf())
    assert r.status_code == 403, r.text
    assert s.whoami() == bob["login"]


def test_an_administrator_is_not_switched_to(target):
    """Upstream's ranks: administrators manage users, not one another.
    Nextcloud knows no ranks. Regression it would catch: the switch asking
    only whether the caller is an administrator."""
    if not _enoiko(target):
        pytest.skip("Nextcloud's administrators are equals")
    base = target["base_url"]
    owner = _admin(target)
    made = []
    try:
        for _ in range(2):
            name = f"imp{uuid.uuid4().hex[:8]}"
            r = owner.s.post(f"{base}/api/admin/users", headers=owner._csrf(), json={
                "username": name, "password": FRESH_PASSWORD,
                "email": f"{name}@example.com", "role": "admin"})
            assert r.status_code == 201, r.text
            made.append((name, r.json()["user"]["id"], _Enoiko(base, name, FRESH_PASSWORD)))
        (name, _, admin), (other, _, _) = made
        for target_name in (other, target["users"]["admin"]["login"]):
            r = admin.impersonate(target_name)
            assert (r.status_code, _message(r)) == (
                403, "Insufficient permissions to impersonate user")
            assert admin.whoami() == name
        r = admin.impersonate(target["users"]["bob"]["login"])
        assert r.status_code == 200, r.text
        assert admin.back().status_code == 200
    finally:
        for _, i, _ in made:
            owner.s.delete(f"{base}/api/admin/users/{i}", headers=owner._csrf())


def test_the_way_back_ends_with_the_session_it_started_from(target):
    """Regression it would catch: an administrator signed out everywhere
    getting a new session from an impersonation still open."""
    if not _enoiko(target):
        pytest.skip("Nextcloud's switch cannot be shown to a scripted client")
    base, bob = target["base_url"], target["users"]["bob"]["login"]
    owner = _admin(target)
    name = f"imp{uuid.uuid4().hex[:8]}"
    r = owner.s.post(f"{base}/api/admin/users", headers=owner._csrf(), json={
        "username": name, "password": FRESH_PASSWORD,
        "email": f"{name}@example.com", "role": "admin"})
    assert r.status_code == 201, r.text
    uid = r.json()["user"]["id"]
    try:
        admin = _Enoiko(base, name, FRESH_PASSWORD)
        assert admin.impersonate(bob).status_code == 200
        r = owner.s.get(f"{base}/api/admin/sessions", params={"user_id": uid},
                        headers=owner._csrf())
        assert r.status_code == 200, r.text
        sessions = r.json().get("sessions") or r.json().get("items")
        for s in sessions:
            d = owner.s.delete(f"{base}/api/admin/sessions/{s['id']}", headers=owner._csrf())
            assert d.status_code in (200, 204), d.text
        r = admin.back()
        assert r.status_code == 403, r.text
        assert admin.s.get(f"{base}/api/auth/me").status_code == 401
    finally:
        owner.s.delete(f"{base}/api/admin/users/{uid}", headers=owner._csrf())
