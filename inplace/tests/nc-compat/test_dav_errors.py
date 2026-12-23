"""A WebDAV request that fails is answered as Nextcloud answers it.

Regression it would catch: errors in upstream's JSON, or with no body at
all, where the desktop client reads ``s:exception`` and shows ``s:message``
(decision ``nc-dav-errors.md``). Runs against the reference too.
"""

from __future__ import annotations

import uuid
import xml.etree.ElementTree as ET

import pytest
import requests

S = "{http://sabredav.org/ns}"
SABRE = "Sabre\\DAV\\Exception\\"


@pytest.fixture
def dav(target):
    cred = target["users"]["Alice"]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])

    def call(method, path, **kw):
        s.cookies.clear()
        return s.request(method, f"{target['base_url']}/remote.php/{path}", **kw)

    return call


def _exception(r):
    assert r.headers["Content-Type"] == "application/xml; charset=utf-8"
    root = ET.fromstring(r.content)
    assert root.tag == "{DAV:}error"
    return root.findtext(f"{S}exception")


@pytest.mark.parametrize("method, path, status, exception", [
    ("PROPFIND", "dav/files/Alice/nothing-here.txt", 404, "NotFound"),
    ("GET", "dav/files/Alice/nothing-here.txt", 404, "NotFound"),
    ("GET", "webdav/nothing-here.txt", 404, "NotFound"),
    ("PROPFIND", "dav/calendars/Alice/nothing", 404, "NotFound"),
    ("PROPFIND", "dav/calendars/bob/personal", 404, "NotFound"),
    ("MKCALENDAR", "dav/calendars/bob/new", 404, "NotFound"),
    ("PROPFIND", "dav/addressbooks/users/Alice/nothing", 404, "NotFound"),
    ("PROPFIND", "dav/addressbooks/users/bob/contacts", 404, "NotFound"),
    ("PROPFIND", "dav/nothing", 404, "NotFound"),
    ("MKCOL", "dav/files/Alice/", 405, "MethodNotAllowed"),
])
def test_the_failure_has_sabres_name(dav, method, path, status, exception):
    r = dav(method, path)
    assert r.status_code == status
    assert _exception(r) == SABRE + exception


def test_a_precondition(dav):
    name = f"dav/files/Alice/{uuid.uuid4().hex}.txt"
    assert dav("PUT", name, data=b"x").status_code == 201
    r = dav("PUT", name, data=b"y", headers={"If-Match": '"no"'})
    assert (r.status_code, _exception(r)) == (412, SABRE + "PreconditionFailed")
    dav("DELETE", name)


@pytest.mark.parametrize("path", [
    "dav/files/Alice/", "webdav/", "dav/", "dav/nothing", "dav/calendars/Alice/"])
@pytest.mark.parametrize("auth", [None, ("Alice", "wrong")])
def test_without_a_sign_in(target, path, auth):
    if auth and target.get("target") == "enoiko" and path == "dav/nothing":
        pytest.skip("not looked at: nobody serves the address")
    r = requests.request("PROPFIND", f"{target['base_url']}/remote.php/{path}", auth=auth)
    assert r.status_code == 401
    assert r.headers["WWW-Authenticate"] == 'Basic realm="Nextcloud", charset="UTF-8"'
    assert _exception(r) == SABRE + "NotAuthenticated"


@pytest.mark.parametrize("tree", ["dav/files/Alice", "webdav"])
def test_a_download_is_a_download(dav, tree):
    name = "%C3%BC%20%22q%22.txt"
    dav("PUT", f"{tree}/{name}", data=b"x")
    r = dav("GET", f"{tree}/{name}")
    dav("DELETE", f"{tree}/{name}")
    assert r.headers["Content-Disposition"] == \
        f"attachment; filename*=UTF-8''{name}; filename=\"{name}\""
    for header, value in {
        "X-Content-Type-Options": "nosniff",
        "X-Frame-Options": "SAMEORIGIN",
        "X-Permitted-Cross-Domain-Policies": "none",
        "X-Robots-Tag": "noindex, nofollow",
    }.items():
        assert r.headers[header] == value


@pytest.mark.parametrize("version", ["v1", "v2"])
def test_ocs_without_a_sign_in(target, version):
    url = f"{target['base_url']}/ocs/{version}.php/cloud/user?format=json"
    headers = {"OCS-APIRequest": "true"}
    r = requests.get(url, headers=headers, auth=("Alice", "wrong"))
    assert r.status_code == 401
    assert r.json()["ocs"]["meta"]["statuscode"] == 997
    assert r.json()["ocs"]["meta"]["message"] == "Unauthorised"
    assert r.headers["WWW-Authenticate"].startswith("Basic ")
    r = requests.get(url, headers=headers)
    assert r.status_code == 401
    assert r.json()["ocs"]["meta"]["message"] == "Current user is not logged in"
    assert "WWW-Authenticate" not in r.headers
