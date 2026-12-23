"""TOTP as a second factor at password login (decision ``nc-totp.md``).

Regression it would catch: upstream had no second factor, and the importer
dropped Nextcloud TOTP registrations, so an account moved over lost its
second factor without notice. Enoiko only: Nextcloud's browser login is a
different protocol (measured in the decision, not replayed here). App
passwords skipping the code is the Nextcloud behaviour clients rely on.
"""

from __future__ import annotations

import base64
import hashlib
import hmac
import struct
import time
import uuid

import pytest
import requests


def _code(secret: str, offset: int = 0) -> str:
    key = base64.b32decode(secret + "=" * (-len(secret) % 8))
    step = int(time.time()) // 30 + offset
    h = hmac.new(key, struct.pack(">Q", step), hashlib.sha1).digest()
    o = h[-1] & 15
    return "%06d" % ((struct.unpack(">I", h[o:o + 4])[0] & 0x7FFFFFFF) % 1_000_000)


def _login(base, user, password, code=None):
    body = {"username": user, "password": password}
    if code is not None:
        body["totp_code"] = code
    return requests.post(f"{base}/api/auth/login", json=body)


def test_totp_second_factor(target):
    if target.get("target") != "enoiko":
        pytest.skip("Enoiko's own login API")
    base = target["base_url"]
    admin = _login(base, target["users"]["admin"]["login"], target["users"]["admin"]["password"])
    assert admin.status_code == 200, admin.text
    ah = {"Authorization": f"Bearer {admin.json()['access_token']}"}
    name, password = f"totp{uuid.uuid4().hex[:8]}", "TotpPin-Pass1!"
    r = requests.post(f"{base}/api/admin/users", headers=ah, json={
        "username": name, "password": password, "email": f"{name}@example.com", "role": "user"})
    assert r.status_code == 201, r.text
    user_id = r.json()["user"]["id"]
    try:
        h = {"Authorization": f"Bearer {_login(base, name, password).json()['access_token']}"}
        assert requests.get(f"{base}/api/auth/totp", headers=h).json() == {
            "enabled": False, "backup_codes_left": 0}

        setup = requests.post(f"{base}/api/auth/totp/setup", headers=h)
        assert setup.status_code == 200, setup.text
        secret = setup.json()["secret"]
        assert setup.json()["otpauth_uri"].startswith("otpauth://totp/")
        # Not enforced before it is confirmed.
        assert _login(base, name, password).status_code == 200
        assert requests.post(f"{base}/api/auth/totp/confirm", headers=h,
                             json={"code": "000000" if _code(secret) != "000000" else "111111"}
                             ).status_code == 403
        r = requests.post(f"{base}/api/auth/totp/confirm", headers=h, json={"code": _code(secret)})
        assert r.status_code == 200, r.text
        backup = r.json()["backup_codes"]
        assert len(backup) == 10
        # A second setup while enabled would let a stolen session swap the secret.
        assert requests.post(f"{base}/api/auth/totp/setup", headers=h).status_code == 409

        # Password alone: asked for the factor. Wrong code: refused.
        r = _login(base, name, password)
        assert r.status_code == 401 and r.json()["error_type"] == "TotpRequired", r.text
        r = _login(base, name, password, "123456" if _code(secret, 1) != "123456" else "654321")
        assert r.status_code == 401 and r.json()["error_type"] == "TotpInvalid", r.text
        # A wrong password with a code is still just a wrong password.
        assert _login(base, name, "nope-nope-nope", _code(secret, 1)).json()["error_type"] != "TotpRequired"

        # The next step's code works once; replaying it is refused.
        code = _code(secret, 1)
        assert _login(base, name, password, code).status_code == 200
        assert _login(base, name, password, code).status_code == 401
        # A backup code works once.
        assert _login(base, name, password, backup[0]).status_code == 200
        assert _login(base, name, password, backup[0]).status_code == 401
        assert requests.get(f"{base}/api/auth/totp", headers=h).json() == {
            "enabled": True, "backup_codes_left": 9}

        # Disabling needs a code too.
        assert requests.post(f"{base}/api/auth/totp/disable", headers=h,
                             json={"code": "nope"}).status_code == 403
        r = requests.post(f"{base}/api/auth/totp/disable", headers=h, json={"code": backup[1]})
        assert r.status_code == 204, r.text
        assert _login(base, name, password).status_code == 200

        # Wrong codes for a change are counted like those of a sign-in.
        secret = requests.post(f"{base}/api/auth/totp/setup", headers=h).json()["secret"]
        r = requests.post(f"{base}/api/auth/totp/confirm", headers=h, json={"code": _code(secret)})
        assert r.status_code == 200, r.text
        backup, answers = r.json()["backup_codes"], []
        while 429 not in answers and len(answers) < 50:
            answers.append(requests.post(f"{base}/api/auth/totp/disable", headers=h,
                                         json={"code": "nope"}).status_code)
        assert set(answers) == {403, 429}, answers
        for change in ("disable", "backup-codes"):
            r = requests.post(f"{base}/api/auth/totp/{change}", headers=h, json={"code": backup[0]})
            assert r.status_code == 429 and r.json()["error_type"] == "TotpLocked", r.text
    finally:
        requests.delete(f"{base}/api/admin/users/{user_id}", headers=ah)
