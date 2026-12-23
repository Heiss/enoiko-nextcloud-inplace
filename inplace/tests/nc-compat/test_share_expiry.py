"""A new share's expiry follows the administrator's settings.

Nextcloud gives new shares a default expiry and can enforce one, per kind
of share (``core`` / ``shareapi_default_internal_expire_date`` and
neighbours, set through the app config). Regression it would catch:
Enoiko ignored those settings, so a migrated server's shares stopped
expiring as its administrator had set (found with Nextcloud's Behat
sharing suite, "expiration doesn't have value +3 days"). Pins the default,
an empty ``expireDate`` asking for none, the enforced maximum and a date
in the past. Runs against the reference too.
"""

from __future__ import annotations

import datetime as dt
import uuid

import pytest
import requests

OCS = {"OCS-APIRequest": "true"}
J = {"format": "json"}
CONFIG = "/ocs/v2.php/apps/provisioning_api/api/v1/config/apps/core"
SHARES = "/ocs/v2.php/apps/files_sharing/api/v1/shares"
KEYS = ("shareapi_default_internal_expire_date", "shareapi_enforce_internal_expire_date",
        "shareapi_internal_expire_after_n_days", "shareapi_default_expire_date",
        "shareapi_expire_after_n_days", "shareapi_enforce_links_password")


def _session(target, uid, secret):
    cred = target["users"][uid]
    s = requests.Session()
    s.auth = (cred["login"], cred[secret])
    s.headers.update(OCS)
    return s


def _day(days):
    return (dt.datetime.now(dt.UTC).date() + dt.timedelta(days=days)).isoformat()


@pytest.fixture
def setup(target):
    base = target["base_url"]
    admin = _session(target, "admin", "password")
    alice = _session(target, "Alice", "app_password")
    uid = target["users"]["Alice"]["login"]
    name = f"exp-{uuid.uuid4().hex[:8]}.txt"
    url = f"{base}/remote.php/dav/files/{uid}/{name}"
    assert alice.put(url, data=b"x").status_code in (201, 204)

    def config(**values):
        for k, v in values.items():
            assert admin.post(f"{base}{CONFIG}/{k}", params=J, data={"value": v}).status_code == 200

    def share(**extra):
        r = alice.post(f"{base}{SHARES}", params=J, data={"path": f"/{name}", **extra})
        meta, data = r.json()["ocs"]["meta"], r.json()["ocs"]["data"]
        if r.status_code == 200:
            alice.delete(f"{base}{SHARES}/{data['id']}", params=J)
            return 200, data["expiration"]
        return meta["statuscode"], meta["message"]

    try:
        yield config, share, target["users"]["bob"]["login"]
    finally:
        for k in KEYS:
            admin.delete(f"{base}{CONFIG}/{k}", params=J)
        alice.delete(url)


def test_default_expiry_of_a_user_share(setup):
    config, share, bob = setup
    user = {"shareType": 0, "shareWith": bob}
    assert share(**user) == (200, None)
    config(shareapi_default_internal_expire_date="yes", shareapi_internal_expire_after_n_days="3")
    assert share(**user) == (200, f"{_day(3)} 23:59:59")
    assert share(**user, expireDate="") == (200, None)
    assert share(**user, expireDate=_day(10)) == (200, f"{_day(10)} 23:59:59")
    assert share(**user, expireDate=_day(-1))[0] == 404


def test_enforced_expiry_of_a_user_share(setup):
    config, share, bob = setup
    user = {"shareType": 0, "shareWith": bob}
    config(shareapi_default_internal_expire_date="yes", shareapi_enforce_internal_expire_date="yes",
           shareapi_internal_expire_after_n_days="3")
    assert share(**user, expireDate="") == (200, f"{_day(3)} 23:59:59")
    assert share(**user, expireDate=_day(3)) == (200, f"{_day(3)} 23:59:59")
    assert share(**user, expireDate=_day(4)) == (
        404, "Cannot set expiration date more than 3 days in the future")


def test_default_expiry_of_a_link(setup):
    config, share, _ = setup
    config(shareapi_default_expire_date="yes", shareapi_expire_after_n_days="5")
    assert share(shareType=3) == (200, f"{_day(5)} 23:59:59")
    assert share(shareType=3, expireDate="") == (200, None)


def test_enforced_link_password(target, setup):
    """`shareapi_enforce_links_password`: a link or share by mail needs a
    password, and keeps it; Enoiko made links without one."""
    config, share, _ = setup
    config(shareapi_enforce_links_password="yes")
    assert share(shareType=3) == (403, "Passwords are enforced for link and mail shares")
    assert share(shareType=4, shareWith="someone@example.com") == (
        403, "Passwords are enforced for link and mail shares")
    assert share(shareType=3, password="Very-Long-Pass-1234")[0] == 200


def test_capabilities_follow_the_settings(target, setup):
    """Clients decide from the capabilities whether to ask for a password
    or an expiry; they stayed "off" whatever the administrator set."""
    config, _, _ = setup
    s = _session(target, "Alice", "app_password")

    def caps():
        r = s.get(f"{target['base_url']}/ocs/v2.php/cloud/capabilities", params=J)
        return r.json()["ocs"]["data"]["capabilities"]["files_sharing"]

    assert caps()["public"]["expire_date"] == {"enabled": False}
    config(shareapi_enforce_links_password="yes", shareapi_default_expire_date="yes",
           shareapi_expire_after_n_days="5", shareapi_default_internal_expire_date="yes",
           shareapi_internal_expire_after_n_days="3")
    got = caps()
    assert got["public"]["password"]["enforced"] is True
    assert got["public"]["expire_date"] == {"enabled": True, "days": 5, "default_days": 5, "enforced": False}
    assert got["public"]["expire_date_internal"] == {"enabled": True, "days": 3, "enforced": False}
