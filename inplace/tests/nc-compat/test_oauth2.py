"""OAuth2 clients of Nextcloud's `oauth2` app (decision ``nc-oauth2.md``).

Regression it would catch: upstream Enoiko is no authorization server, so
every integration registered as an OAuth2 client stopped working after the
move: `/apps/oauth2/api/v1/token` did not exist and a Bearer token was
refused on WebDAV and OCS. Pinned on both targets. Only registering the
client and the browser consent differ (`occ` and the login flow page on
Nextcloud, the admin API and the consent API on Enoiko); everything a
client sends from then on is the same request.
"""

from __future__ import annotations

import base64
import json
import os
import re
import shlex
import subprocess
from urllib.parse import parse_qs, urlparse

import requests

REDIRECT = "http://localhost:9999/cb"


def _nc_client(target):
    out = subprocess.run(
        ["docker", "exec", "-u", "www-data", os.environ.get("NC_REF_CONTAINER", "nc-compat-ref"),
         "php", "occ", "oauth2:add-client", "compat-pin", REDIRECT, "--output=json"],
        check=True, capture_output=True, text=True).stdout
    c = json.loads(out)
    return c["clientId"], c["clientSecret"], lambda: subprocess.run(
        ["docker", "exec", "-u", "www-data", os.environ.get("NC_REF_CONTAINER", "nc-compat-ref"),
         "php", "occ", "oauth2:remove-client", c["clientId"]], capture_output=True)


def _nc_code(base, user, password, client_id):
    s = requests.Session()
    s.get(f"{base}/login")
    token = s.get(f"{base}/csrftoken").json()["token"]
    s.post(f"{base}/login", data={"user": user, "password": password, "requesttoken": token,
                                  "timezone": "UTC", "timezone_offset": "0"},
           headers={"Origin": base}, allow_redirects=False)
    r = s.get(f"{base}/apps/oauth2/authorize", allow_redirects=False, params={
        "response_type": "code", "client_id": client_id, "redirect_uri": REDIRECT, "state": "xyz"})
    assert r.status_code == 303, r.text
    page = s.get(r.headers["location"], allow_redirects=False).text
    flow = json.loads(base64.b64decode(
        re.search(r'initial-state-core-loginFlowAuth" value="([^"]+)"', page).group(1)))
    s.get(f"{base}/login/flow/grant", params={
        "stateToken": flow["stateToken"], "clientIdentifier": client_id})
    token = s.get(f"{base}/csrftoken").json()["token"]
    r = s.post(f"{base}/login/flow", allow_redirects=False, headers={"Origin": base}, data={
        "stateToken": flow["stateToken"], "clientIdentifier": client_id, "requesttoken": token})
    return r.headers["location"]


def _jwt(base, user, password):
    r = requests.post(f"{base}/api/auth/login", json={"username": user, "password": password})
    assert r.status_code == 200, r.text
    return {"Authorization": f"Bearer {r.json()['access_token']}"}


def _enoiko_client(target):
    base, admin = target["base_url"], target["users"]["admin"]
    h = _jwt(base, admin["login"], admin["password"])
    r = requests.post(f"{base}/api/admin/nextcloud/oauth2-clients", headers=h,
                      json={"name": "compat-pin", "redirect_uri": REDIRECT})
    assert r.status_code == 201, r.text
    c = r.json()
    # The secret is shown once.
    listed = requests.get(f"{base}/api/admin/nextcloud/oauth2-clients", headers=h).json()
    assert all("client_secret" not in x for x in listed)
    return c["client_id"], c["client_secret"], lambda: requests.delete(
        f"{base}/api/admin/nextcloud/oauth2-clients/{c['id']}", headers=h)


def _enoiko_code(base, user, password, client_id):
    r = requests.get(f"{base}/apps/oauth2/authorize", allow_redirects=False, params={
        "response_type": "code", "client_id": client_id, "redirect_uri": REDIRECT, "state": "xyz"})
    assert r.status_code in (302, 303, 307), r.text
    assert "/oauth2/authorize?client_id=" in r.headers["location"]
    h = _jwt(base, user, password)
    r = requests.get(f"{base}/api/auth/oauth2/clients/{client_id}", headers=h)
    assert r.json() == {"name": "compat-pin"}, r.text
    r = requests.post(f"{base}/api/auth/oauth2/grant", headers=h,
                      json={"client_id": client_id, "state": "xyz"})
    assert r.status_code == 200, r.text
    return r.json()["redirect_url"]


def test_oauth2_code_token_refresh_and_bearer(target):
    base = target["base_url"]
    nc = target.get("target") == "nextcloud"
    bob = target["users"]["bob"]
    client_id, secret, remove = (_nc_client if nc else _enoiko_client)(target)
    try:
        landed = (_nc_code if nc else _enoiko_code)(base, bob["login"], bob["password"], client_id)
        # The registered redirect URI, state first, then the code.
        assert landed.startswith(REDIRECT + "?state=xyz&code="), landed
        code = parse_qs(urlparse(landed).query)["code"][0]

        def token(**form):
            return requests.post(f"{base}/apps/oauth2/api/v1/token", data=form)

        r = token(grant_type="authorization_code", code=code, redirect_uri=REDIRECT,
                  client_id=client_id, client_secret="wrong")
        assert (r.status_code, r.json()) == (400, {"error": "invalid_client"})
        r = token(grant_type="password", code=code, client_id=client_id, client_secret=secret)
        assert (r.status_code, r.json()) == (400, {"error": "invalid_grant"})

        r = token(grant_type="authorization_code", code=code, redirect_uri=REDIRECT,
                  client_id=client_id, client_secret=secret)
        assert r.status_code == 200, r.text
        t = r.json()
        assert set(t) == {"access_token", "token_type", "expires_in", "refresh_token", "user_id"}
        assert (t["token_type"], t["expires_in"], t["user_id"]) == ("Bearer", 3600, "bob")
        # A code works once.
        r = token(grant_type="authorization_code", code=code, redirect_uri=REDIRECT,
                  client_id=client_id, client_secret=secret)
        assert (r.status_code, r.json()) == (400, {"error": "invalid_request"})

        def dav(access):
            return requests.request("PROPFIND", f"{base}/remote.php/dav/files/bob/",
                                    headers={"Authorization": f"Bearer {access}", "Depth": "0"})

        assert dav(t["access_token"]).status_code == 207
        r = requests.get(f"{base}/ocs/v2.php/cloud/user?format=json", headers={
            "Authorization": f"Bearer {t['access_token']}", "OCS-APIRequest": "true"})
        assert r.status_code == 200 and r.json()["ocs"]["data"]["id"] == "bob", r.text
        assert dav("not-a-token").status_code == 401

        # Refresh with HTTP Basic client authentication: both tokens rotate,
        # and the old access and refresh tokens stop working at once.
        r = requests.post(f"{base}/apps/oauth2/api/v1/token", auth=(client_id, secret), data={
            "grant_type": "refresh_token", "refresh_token": t["refresh_token"]})
        assert r.status_code == 200, r.text
        t2 = r.json()
        assert t2["access_token"] != t["access_token"]
        assert dav(t["access_token"]).status_code == 401
        assert dav(t2["access_token"]).status_code == 207
        r = token(grant_type="refresh_token", refresh_token=t["refresh_token"],
                  client_id=client_id, client_secret=secret)
        assert (r.status_code, r.json()) == (400, {"error": "invalid_request"})

        # The access token is also the app password behind the grant, so it
        # works as a Basic password, and must stop working that way when it
        # expires too. Regression (found in review): only the Bearer path
        # checked the expiry, so an expired token kept working as Basic until
        # the client refreshed. Enoiko only: it needs the clock moved in the
        # database.
        psql = os.environ.get("NC_COMPAT_PSQL")
        if not nc and psql:
            assert requests.request("PROPFIND", f"{base}/remote.php/dav/files/bob/",
                                    auth=("bob", t2["access_token"]),
                                    headers={"Depth": "0"}).status_code == 207
            subprocess.run([*shlex.split(psql), "-v", "ON_ERROR_STOP=1", "-qc",
                            "UPDATE inplace.nc_oauth_grants SET access_expires_at = now() "
                            "- interval '1 second' WHERE access_expires_at > now()"],
                           check=True, capture_output=True)
            assert dav(t2["access_token"]).status_code == 401
            assert requests.request("PROPFIND", f"{base}/remote.php/dav/files/bob/",
                                    auth=("bob", t2["access_token"]),
                                    headers={"Depth": "0"}).status_code == 401
            # The refresh token still works, as on Nextcloud.
            r = token(grant_type="refresh_token", refresh_token=t2["refresh_token"],
                      client_id=client_id, client_secret=secret)
            assert r.status_code == 200, r.text
            assert dav(r.json()["access_token"]).status_code == 207

        # Only `code` is offered; the error goes back to the client.
        r = requests.get(f"{base}/apps/oauth2/authorize", allow_redirects=False, params={
            "response_type": "token", "client_id": client_id, "state": "xyz"})
        assert r.headers["location"] == REDIRECT + "?error=unsupported_response_type&state=xyz"
    finally:
        remove()
