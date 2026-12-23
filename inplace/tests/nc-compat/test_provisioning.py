"""The provisioning API manages accounts and groups as Nextcloud's does.

Administrators script user management against ``/ocs/v{1,2}.php/cloud/
users`` and ``cloud/groups``, and Nextcloud's own test suites create their
accounts through it. Regression it would catch: Enoiko answered only
``GET cloud/users/{userid}``, so every script that creates, disables or
deletes an account, or changes its groups, failed after the move
(decision ``nc-provisioning.md``). Pins the statuscodes a script reads
(101, 102, 104, 113, 998), the v1/v2 envelopes, the refusal for
non-administrators, and that a created account can sign in. Runs against
the reference too.
"""

from __future__ import annotations

import uuid

import requests

OCS = {"OCS-APIRequest": "true"}
PASSWORD = "Prov-Pass-7351!x"


def _session(target, uid, secret="password"):
    cred = target["users"][uid]
    s = requests.Session()
    s.auth = (cred["login"], cred[secret])
    s.headers.update(OCS)
    return s


def _client_secret(target, uid):
    """What a client signs in with: the password on Nextcloud; an app
    password on Enoiko, whose Nextcloud door takes no login passwords
    outside the provisioning API."""
    if target.get("target") != "enoiko":
        return PASSWORD
    base = target["base_url"]
    r = requests.post(f"{base}/api/auth/login", json={"username": uid, "password": PASSWORD})
    assert r.status_code == 200, r.text
    r = requests.post(
        f"{base}/api/auth/app-passwords",
        headers={"Authorization": f"Bearer {r.json()['access_token']}"},
        json={"label": "nc-compat", "scopes": "enoiko:files:rw,enoiko:sharing:ro"},
    )
    assert r.status_code in (200, 201), r.text
    return r.json()["password"]


def _meta(r):
    return r.json()["ocs"]["meta"]


def _data(r):
    return r.json()["ocs"]["data"]


def test_non_admin_is_refused(target):
    base = target["base_url"]
    bob = _session(target, "bob", "app_password")
    r = bob.get(f"{base}/ocs/v2.php/cloud/users", params={"format": "json"})
    assert r.status_code == 403 and _meta(r)["statuscode"] == 403
    r = bob.get(f"{base}/ocs/v1.php/cloud/users", params={"format": "json"})
    assert r.status_code == 200 and _meta(r)["statuscode"] == 403
    r = bob.post(f"{base}/ocs/v2.php/cloud/groups", params={"format": "json"}, data={"groupid": "x-nope"})
    assert r.status_code == 403
    r = bob.post(
        f"{base}/ocs/v2.php/cloud/users",
        params={"format": "json"},
        data={"userid": "x-nope", "password": PASSWORD},
    )
    assert r.status_code == 403


def test_unknown_account_does_not_exist(target):
    """Nextcloud's integration suites look an account up and create it only
    when the lookup fails. Enoiko answered an unknown uid with HTTP 200 and
    "User not found" on v2, so no account was ever created and every Behat
    sharing scenario signed in as a user that did not exist."""
    base = target["base_url"]
    for who in ("admin", "bob"):
        s = _session(target, who, "app_password")
        r = s.get(f"{base}/ocs/v2.php/cloud/users/x-nobody-here", params={"format": "json"})
        assert r.status_code == 404, who
        assert _meta(r)["statuscode"] == 404 and _meta(r)["message"] == "User does not exist"
        r = s.get(f"{base}/ocs/v1.php/cloud/users/x-nobody-here", params={"format": "json"})
        assert r.status_code == 200 and _meta(r)["statuscode"] == 404


def test_account_and_group_lifecycle(target):
    base = target["base_url"]
    admin = _session(target, "admin")
    bob_uid = target["users"]["bob"]["login"]
    tag = uuid.uuid4().hex[:8]
    uid, gid = f"prov{tag}", f"provgrp{tag}"
    users = f"{base}/ocs/v2.php/cloud/users"
    groups = f"{base}/ocs/v2.php/cloud/groups"
    j = {"format": "json"}
    try:
        r = admin.post(groups, params=j, data={"groupid": gid})
        assert r.status_code == 200, r.text
        r = admin.post(groups, params=j, data={"groupid": gid})
        assert _meta(r)["statuscode"] == 102 and r.status_code == 400

        r = admin.post(
            users,
            params=j,
            data={
                "userid": uid,
                "password": PASSWORD,
                "displayName": "Prov One",
                "email": f"{uid}@example.org",
                "groups[]": gid,
            },
        )
        assert r.status_code == 200, r.text
        assert _data(r) == {"id": uid}
        r = admin.post(users, params=j, data={"userid": uid, "password": PASSWORD})
        assert _meta(r)["statuscode"] == 102
        r = admin.post(users, params=j, data={"userid": "bad id!", "password": PASSWORD})
        assert _meta(r)["statuscode"] == 101
        r = admin.post(
            users, params=j, data={"userid": f"x{uid}", "password": PASSWORD, "groups[]": "nope-" + tag}
        )
        assert _meta(r)["statuscode"] == 104
        r = admin.post(users, params=j, data={"userid": f"x{uid}"})
        assert _meta(r)["statuscode"] == 108

        r = admin.get(users, params={**j, "search": uid})
        assert _data(r) == {"users": [uid]}
        r = admin.get(f"{users}/{uid}/groups", params=j)
        assert _data(r) == {"groups": [gid]}
        r = admin.get(f"{groups}/{gid}/users", params=j)
        assert _data(r) == {"users": [uid]}
        r = admin.get(f"{groups}/{gid}", params=j)
        assert _data(r) == {"users": [uid]}
        r = admin.get(groups, params={**j, "search": gid})
        assert _data(r) == {"groups": [gid]}
        r = admin.get(f"{users}/details", params={**j, "search": uid})
        one = _data(r)["users"][uid]
        assert one["id"] == uid and one["displayname"] == "Prov One"
        assert one["enabled"] is True and one["groups"] == [gid]
        assert one["email"] == f"{uid}@example.org"
        # The instance's default quota: none on the reference, the role's
        # default on Enoiko; either way the same in `quota` and `total`.
        assert one["quota"]["quota"] == one["quota"]["total"]

        # The new account signs in, sees its own groups and not bob's.
        me = requests.Session()
        me.auth = (uid, _client_secret(target, uid))
        me.headers.update(OCS)
        r = me.get(f"{base}/ocs/v2.php/cloud/user", params=j)
        assert r.status_code == 200 and _data(r)["id"] == uid
        assert _data(me.get(f"{users}/{uid}/groups", params=j)) == {"groups": [gid]}
        r = me.get(f"{users}/{bob_uid}/groups", params=j)
        assert r.status_code == 404 and _meta(r)["statuscode"] == 998

        r = admin.put(f"{users}/{uid}", params=j, data={"key": "displayname", "value": "Prov Uno"})
        assert r.status_code == 200, r.text
        r = admin.put(f"{users}/{uid}", params=j, data={"key": "quota", "value": "1 GB"})
        assert r.status_code == 200, r.text
        r = admin.put(f"{users}/{uid}", params=j, data={"key": "bogus", "value": "x"})
        assert _meta(r)["statuscode"] == 113
        one = _data(admin.get(f"{users}/details", params={**j, "search": uid}))["users"][uid]
        assert one["displayname"] == "Prov Uno"
        assert one["quota"]["quota"] == 1 << 30

        assert admin.put(f"{users}/{uid}/disable", params=j).status_code == 200
        assert me.get(f"{base}/ocs/v2.php/cloud/user", params=j).status_code == 401
        assert admin.put(f"{users}/{uid}/enable", params=j).status_code == 200
        assert me.get(f"{base}/ocs/v2.php/cloud/user", params=j).status_code == 200

        # Enoiko keeps a seeded group from going empty; with bob in it the
        # removal is the same on both servers.
        r = admin.post(f"{users}/{bob_uid}/groups", params=j, data={"groupid": gid})
        assert r.status_code == 200, r.text
        r = admin.delete(f"{users}/{uid}/groups", params=j, data={"groupid": gid})
        assert r.status_code == 200, r.text
        assert _data(admin.get(f"{groups}/{gid}/users", params=j)) == {"users": [bob_uid]}
        r = admin.post(f"{users}/{uid}/groups", params=j, data={"groupid": "nope-" + tag})
        assert _meta(r)["statuscode"] == 102
        r = admin.post(f"{users}/ghost{tag}/groups", params=j, data={"groupid": gid})
        assert _meta(r)["statuscode"] == 103
        r = admin.get(f"{groups}/nope-{tag}/users", params=j)
        assert r.status_code == 404

        # v1 speaks the same, with HTTP 200 and statuscode 100.
        r = admin.get(f"{base}/ocs/v1.php/cloud/users", params={**j, "search": uid})
        assert r.status_code == 200 and _meta(r)["statuscode"] == 100
        assert _data(r) == {"users": [uid]}
    finally:
        admin.delete(f"{users}/{uid}", params=j)
        admin.delete(f"{groups}/{gid}", params=j)
    r = admin.delete(f"{users}/{uid}", params=j)
    assert r.status_code == 404 and _meta(r)["statuscode"] == 998
    r = admin.delete(f"{groups}/{gid}", params=j)
    assert _meta(r)["statuscode"] == 101
    assert _data(admin.get(users, params={**j, "search": uid})) == {"users": []}

    admin_uid = target["users"]["admin"]["login"]
    r = admin.delete(f"{users}/{admin_uid}/groups", params=j, data={"groupid": "admin"})
    assert _meta(r)["statuscode"] == 105
    r = admin.delete(f"{groups}/admin", params=j)
    assert _meta(r)["statuscode"] == 102


def test_admin_app_password_reads_but_does_not_change(target):
    """An administrator's app password reads the roster; changes are 403.

    Nextcloud asks for password confirmation before any change, which an
    app password cannot give. The group ``admin`` stands for the
    administrators on both servers.
    """
    base = target["base_url"]
    admin = _session(target, "admin", "app_password")
    admin_uid = target["users"]["admin"]["login"]
    bob_uid = target["users"]["bob"]["login"]
    ocs = f"{base}/ocs/v2.php/cloud"
    j = {"format": "json"}
    r = admin.get(f"{ocs}/users", params={**j, "search": bob_uid})
    assert r.status_code == 200, r.text
    assert bob_uid in _data(r)["users"]
    r = admin.get(f"{ocs}/users/details", params={**j, "search": bob_uid})
    assert _data(r)["users"][bob_uid]["id"] == bob_uid
    assert "admin" in _data(admin.get(f"{ocs}/groups", params={**j, "search": "admin"}))["groups"]
    assert admin_uid in _data(admin.get(f"{ocs}/groups/admin/users", params=j))["users"]
    assert "admin" in _data(admin.get(f"{ocs}/users/{admin_uid}/groups", params=j))["groups"]
    r = admin.get(f"{ocs}/groups/nope-{uuid.uuid4().hex[:6]}/users", params=j)
    assert r.status_code == 404

    for method, path, data in [
        ("POST", "/groups", {"groupid": "x-nope"}),
        ("POST", "/users", {"userid": "x-nope", "password": PASSWORD}),
        ("PUT", f"/users/{bob_uid}/disable", None),
        ("DELETE", f"/users/{admin_uid}/groups", {"groupid": "admin"}),
    ]:
        r = admin.request(method, f"{ocs}{path}", params=j, data=data)
        assert r.status_code == 403, (path, r.text)
        assert _meta(r)["message"] == "Password confirmation is required"


def test_password_door_guards(target):
    """The login password opens the provisioning API to administrators
    without a second factor only.

    Regression it would catch: the password door added for Nextcloud's
    "password confirmation" let in a non-administrator, or an
    administrator enrolled in TOTP, whose password alone must not be
    enough (Nextcloud refuses Basic auth with a password there too).
    Enoiko only: it is the guard on Enoiko's own door.
    """
    if target.get("target") != "enoiko":
        import pytest

        pytest.skip("guards of Enoiko's password door")
    from test_totp import _code

    base = target["base_url"]
    admin = _session(target, "admin")
    users = f"{base}/ocs/v2.php/cloud/users"
    j = {"format": "json"}
    tag = uuid.uuid4().hex[:8]
    plain, boss = f"plain{tag}", f"boss{tag}"
    try:
        assert admin.post(users, params=j, data={"userid": plain, "password": PASSWORD}).status_code == 200
        r = admin.post(users, params=j, data={"userid": boss, "password": PASSWORD, "groups[]": "admin"})
        assert r.status_code == 200, r.text

        def as_(uid, pw=PASSWORD):
            s = requests.Session()
            s.auth = (uid, pw)
            s.headers.update(OCS)
            return s.get(users, params=j)

        assert as_(plain).status_code == 401
        assert as_(boss).status_code == 200
        assert as_(boss, PASSWORD + "x").status_code == 401

        # With TOTP the password alone no longer opens the door.
        login = requests.post(f"{base}/api/auth/login", json={"username": boss, "password": PASSWORD})
        h = {"Authorization": f"Bearer {login.json()['access_token']}"}
        secret = requests.post(f"{base}/api/auth/totp/setup", headers=h).json()["secret"]
        r = requests.post(f"{base}/api/auth/totp/confirm", headers=h, json={"code": _code(secret)})
        assert r.status_code == 200, r.text
        assert as_(boss).status_code == 401
    finally:
        admin.delete(f"{users}/{plain}", params=j)
        admin.delete(f"{users}/{boss}", params=j)


def test_own_account_details_are_complete(target):
    """``cloud/users/<self>`` answers every account field with its scope,
    as ``cloud/user`` does, and the capabilities name the scope version.
    Regression it would catch: upstream answered a dozen keys, so the
    Android app's account screen showed no scopes and typed clients missed
    keys."""
    u = target["users"]["Alice"]
    s = requests.Session()
    s.auth = (u["login"], u["app_password"])
    s.headers["OCS-APIRequest"] = "true"
    base = target["base_url"]
    d = s.get(f"{base}/ocs/v2.php/cloud/users/{u['login']}", params={"format": "json"}).json()["ocs"]["data"]
    for key in ("displayname", "displaynameScope", "phoneScope", "biography", "pronouns",
                "additional_mail", "backendCapabilities", "lastLoginTimestamp", "locale", "subadmin"):
        assert key in d, key
    assert d["id"] == u["login"]
    caps = s.get(f"{base}/ocs/v2.php/cloud/capabilities", params={"format": "json"}).json()
    p = caps["ocs"]["data"]["capabilities"]["provisioning_api"]
    assert p["AccountPropertyScopesVersion"] == 2


def test_an_unknown_account_is_not_found(target):
    """Scripts look for an account by the status alone and make it on a 404.
    Version 2 answered 200, and neither took an administrator's password on
    this address (found by Nextcloud's own suites)."""
    for version, status in (("v1", 200), ("v2", 404)):
        r = requests.get(f"{target['base_url']}/ocs/{version}.php/cloud/users/nobody-here",
                         params={"format": "json"}, headers={"OCS-APIRequest": "true"},
                         auth=(target["users"]["admin"]["login"], target["users"]["admin"]["password"]))
        meta = r.json()["ocs"]["meta"]
        assert (r.status_code, meta["statuscode"]) == (status, 404)
        assert meta["message"] == "User does not exist"


def test_details_of_groups(target):
    # Regression: 998 for the addresses the administration reads its lists
    # of groups and of their accounts from.
    s = _session(target, "admin")
    base = f"{target['base_url']}/ocs/v2.php/cloud"
    gid, uid = f"det{uuid.uuid4().hex[:8]}", f"det{uuid.uuid4().hex[:8]}"
    s.post(f"{base}/groups", data={"groupid": gid})
    s.post(f"{base}/users", data={"userid": uid, "password": PASSWORD, "groups[]": gid})
    try:
        r = s.get(f"{base}/groups/details", params={"format": "json", "search": gid})
        assert r.json()["ocs"]["data"]["groups"] == [{
            "id": gid, "displayname": gid, "usercount": 1, "disabled": 0,
            "canAdd": True, "canRemove": True}]
        s.put(f"{base}/users/{uid}/disable")
        r = s.get(f"{base}/groups/details", params={"format": "json", "search": gid})
        assert r.json()["ocs"]["data"]["groups"][0]["disabled"] == 1
        r = s.get(f"{base}/groups/{gid}/users/details", params={"format": "json"})
        users = r.json()["ocs"]["data"]["users"]
        assert list(users) == [uid]
        # No address was given, so none is made up.
        assert not users[uid]["email"]
        r = s.get(f"{base}/groups/no-such-group/users/details", params={"format": "json"})
        assert (r.status_code, _meta(r)["statuscode"]) == (404, 998)
    finally:
        s.delete(f"{base}/users/{uid}")
        s.delete(f"{base}/groups/{gid}")


def test_the_fields_of_an_account(target):
    base = f"{target['base_url']}/ocs/v2.php/cloud/user/fields"
    own = _session(target, "Alice", "app_password")
    fields = own.get(base, params={"format": "json"}).json()["ocs"]["data"]
    assert {"displayname", "email", "phone", "additional_mail"} <= set(fields)
    assert own.get(f"{base}/bob", params={"format": "json"}).status_code == 404
    admin = _session(target, "admin", "app_password")
    assert admin.get(f"{base}/bob", params={"format": "json"}).json()["ocs"]["data"] == fields


def test_an_administrator_sets_addresses(target):
    # Regression: 101 for `email` and 113 for `additional_mail`, so that
    # scripts could not give an account its address.
    s = _session(target, "admin")
    base, j = f"{target['base_url']}/ocs/v2.php/cloud/users", {"format": "json"}
    tag = uuid.uuid4().hex[:8]
    user, mail = f"{base}/mail{tag}", f"{tag}@example.com"
    s.post(base, data={"userid": f"mail{tag}", "password": PASSWORD})

    def change(path="", **data):
        return _meta(s.put(user + path, params=j, data=data))["statuscode"]

    def now():
        d = _data(s.get(user, params=j))
        return d["email"], d["additional_mail"]

    try:
        assert change(key="email", value=mail.upper()) == 200
        assert change(key="email", value="nonsense") == 101
        assert change(key="additional_mail", value=f"a{mail}") == 200
        assert change(key="additional_mail", value=f"b{mail}") == 200
        for refused in (f"a{mail}", mail, "nonsense"):
            assert change(key="additional_mail", value=refused) == 101
        assert now() == (mail, [f"a{mail}", f"b{mail}"])
        assert change("/additional_mail", key=f"a{mail}", value="") == 200
        assert change(key="email", value="") == 200
        assert now() == (None, [f"b{mail}"])
    finally:
        s.delete(user)
