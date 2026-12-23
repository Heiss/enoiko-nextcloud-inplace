"""Nextcloud's app config is a store an administrator changes.

Administrators and Nextcloud's own test suites change server settings
(``core`` / ``shareapi_default_internal_expire_date`` and the like) through
``/ocs/v{1,2}.php/apps/provisioning_api/api/v1/config/apps``. Regression it
would catch: Enoiko had no such store, so the setting was lost and every
sharing rule that depends on it behaved as the default (decision
``nc-app-config.md``). Pins the answers' shapes, the default value, the
keys Nextcloud refuses, and that only an administrator reads or changes a
setting. Runs against the reference too.
"""

from __future__ import annotations

import uuid

import requests

OCS = {"OCS-APIRequest": "true"}
J = {"format": "json"}
BASE = "/ocs/v2.php/apps/provisioning_api/api/v1/config/apps"


def _session(target, uid, secret):
    cred = target["users"][uid]
    s = requests.Session()
    s.auth = (cred["login"], cred[secret])
    s.headers.update(OCS)
    return s


def _data(r):
    return r.json()["ocs"]["data"]


def test_settings_round_trip(target):
    base = target["base_url"]
    admin = _session(target, "admin", "password")
    key = f"compat_probe_{uuid.uuid4().hex[:8]}"
    url = f"{base}{BASE}/core/{key}"
    try:
        r = admin.get(url, params=J)
        assert r.status_code == 200 and _data(r) == {"data": ""}
        r = admin.get(url, params={**J, "defaultValue": "dflt"})
        assert _data(r) == {"data": "dflt"}

        r = admin.post(url, params=J, data={"value": "7"})
        assert r.status_code == 200 and _data(r) == [], r.text
        assert _data(admin.get(url, params=J)) == {"data": "7"}
        assert key in _data(admin.get(f"{base}{BASE}/core", params=J))["data"]
        assert "core" in _data(admin.get(f"{base}{BASE}", params=J))["data"]
        # v1 carries the same, inside its own envelope.
        r = admin.get(f"{base}{BASE.replace('v2.php', 'v1.php')}/core/{key}", params=J)
        assert r.json()["ocs"]["meta"]["statuscode"] == 100 and _data(r) == {"data": "7"}

        assert admin.delete(url, params=J).status_code == 200
        assert _data(admin.get(url, params=J)) == {"data": ""}
    finally:
        admin.delete(url, params=J)


def test_typed_booleans(target):
    """Four sharing switches are typed booleans on Nextcloud 35: "yes",
    "true", "on" are stored and read back as "1", their opposites as "0",
    anything else fails with 500. The others keep the text. An import
    reads these rows, so the layer stores them the same way."""
    base = target["base_url"]
    admin = _session(target, "admin", "password")
    typed = f"{base}{BASE}/core/shareapi_enforce_links_password"
    text = f"{base}{BASE}/core/shareapi_default_internal_expire_date"
    try:
        for given, stored in (("yes", "1"), ("true", "1"), ("on", "1"), ("no", "0"), ("0", "0")):
            assert admin.post(typed, params=J, data={"value": given}).status_code == 200
            assert _data(admin.get(typed, params=J)) == {"data": stored}, given
        assert admin.post(typed, params=J, data={"value": "maybe"}).status_code == 500
        assert admin.post(text, params=J, data={"value": "true"}).status_code == 200
        assert _data(admin.get(text, params=J)) == {"data": "true"}
    finally:
        admin.delete(typed, params=J)
        admin.delete(text, params=J)


def test_keys_nextcloud_refuses(target):
    base = target["base_url"]
    admin = _session(target, "admin", "password")
    for app, key in (("files_sharing", "enabled"), ("core", "public_files"),
                     ("core", "encryption_enabled")):
        r = admin.post(f"{base}{BASE}/{app}/{key}", params=J, data={"value": "no"})
        assert r.status_code == 403, (app, key)
        assert _data(r) == {"data": {"message": "The given key can not be set"}}


def test_only_an_administrator(target):
    base = target["base_url"]
    bob = _session(target, "bob", "app_password")
    url = f"{base}{BASE}/core/shareapi_default_expire_date"
    assert bob.get(url, params=J).status_code == 403
    assert bob.post(url, params=J, data={"value": "yes"}).status_code == 403
    assert bob.delete(url, params=J).status_code == 403
