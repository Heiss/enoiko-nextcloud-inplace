"""Link passwords are generated and checked like Nextcloud's password_policy app.

The apps ask ``generate`` when someone protects a link with a password,
and read the ``password_policy`` capability for the rules. Regression it
would catch: the block was missing and both calls answered 404, so the
share sheet's "generate password" failed (decision
``nc-password-policy.md``). Runs against the reference too.
"""

from __future__ import annotations

import requests

OCS = {"OCS-APIRequest": "true"}
API = "/ocs/v2.php/apps/password_policy/api/v1"


def _session(target, uid):
    cred = target["users"][uid]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    s.headers.update(OCS)
    s.params = {"format": "json"}
    return s


def test_capability_generate_and_validate(target):
    base = target["base_url"]
    s = _session(target, "bob")
    caps = s.get(f"{base}/ocs/v2.php/cloud/capabilities").json()["ocs"]["data"]["capabilities"]
    policy = caps["password_policy"]
    assert policy["api"]["generate"].endswith(f"{API}/generate")
    assert policy["api"]["validate"].endswith(f"{API}/validate")
    min_length = policy["policies"]["account"]["minLength"]
    assert policy["minLength"] == min_length
    for key in ("enforceNumericCharacters", "enforceSpecialCharacters", "enforceUpperLowerCase"):
        assert isinstance(policy[key], bool)

    r = s.get(f"{base}{API}/generate")
    assert r.status_code == 200, r.text
    password = r.json()["ocs"]["data"]["password"]
    assert len(password) >= max(min_length, 8)

    r = s.post(f"{base}{API}/validate", data={"password": password})
    assert r.json()["ocs"]["data"] == {"passed": True}

    r = s.post(f"{base}{API}/validate", data={"password": "abc"})
    d = r.json()["ocs"]["data"]
    assert d["passed"] is False
    assert f"at least {min_length} characters long" in d["reason"]

    # v1 answers too (HTTP 200, statuscode 100).
    r = s.get(f"{base}/ocs/v1.php/apps/password_policy/api/v1/generate")
    assert r.json()["ocs"]["meta"]["statuscode"] == 100


def test_needs_a_login(target):
    r = requests.get(f"{target['base_url']}{API}/generate", headers=OCS, params={"format": "json"})
    assert r.status_code == 401
