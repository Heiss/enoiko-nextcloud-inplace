"""The instance's own name, colours and pictures in the capabilities.

What the reference derives from a colour is pinned in the unit tests of
``src/inplace/theming.rs``; here the way from the administration to the
answer the apps read. Nextcloud's own settings page has no API to compare
with, so this runs on Enoiko only.
"""

from __future__ import annotations

import pytest
import requests

from test_share_mounts import OCS, _token

PNG = (b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x02\x00\x00\x00"
       b"\x90wS\xde\x00\x00\x00\x0cIDATx\x9cc\xf8\xcf\xc0\x00\x00\x03\x01\x01\x00\xc9\xfe\x92\xef"
       b"\x00\x00\x00\x00IEND\xaeB`\x82")
SVG = b'<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>'


@pytest.fixture
def admin(target):
    if target.get("target") != "enoiko":
        pytest.skip("Enoiko's administration")
    api = f"{target['base_url']}/api/admin/nextcloud/theming"
    s = requests.Session()
    s.headers.update(_token(target, "admin"))
    s.api = api
    yield s
    s.put(api, json={})
    s.delete(f"{api}/logo")
    s.delete(f"{api}/background")


def _theming(target):
    r = requests.get(f"{target['base_url']}/ocs/v2.php/cloud/capabilities?format=json", headers=OCS)
    return r.json()["ocs"]["data"]["capabilities"]["theming"]


def test_name_and_colours_reach_the_apps(target, admin):
    before = _theming(target)
    r = admin.put(admin.api, json={"name": "Our cloud", "slogan": "A & b",
                                   "primary_color": "#111111", "background_color": "#ffffff"})
    assert r.status_code == 200, r.text
    now = _theming(target)
    assert (now["name"], now["slogan"], now["url"]) == ("Our cloud", "A & b", before["url"])
    assert (now["color"], now["color-text"], now["color-element"]) == ("#111111", "#ffffff", "#5e5e5e")
    assert (now["background"], now["background-text"]) == ("#ffffff", "#000000")
    assert now["cacheBuster"] != before["cacheBuster"]
    # The product stays what the clients know.
    assert requests.get(f"{target['base_url']}/status.php").json()["productname"] == "Nextcloud"
    assert admin.put(admin.api, json={}).status_code == 200
    assert _theming(target) == before


def test_a_logo_is_served_without_a_sign_in_and_runs_nothing(target, admin):
    for data, mime in ((PNG, "image/png"), (SVG, "image/svg+xml")):
        assert admin.put(f"{admin.api}/logo", data=data).status_code == 200
        r = requests.get(_theming(target)["logo"].replace("localhost", "127.0.0.1"))
        assert r.status_code == 200, r.url
        assert r.content == data and r.headers["content-type"] == mime
        policy = r.headers["content-security-policy"]
        assert "sandbox" in policy or (mime == "image/png" and "script-src 'none'" in policy)
        assert r.headers["content-disposition"] == "attachment"
    assert admin.delete(f"{admin.api}/logo").status_code == 200
    assert "/core/img/logo/logo.svg" in _theming(target)["logo"]


def test_only_pictures_colours_and_web_addresses_are_taken(target, admin):
    assert admin.put(f"{admin.api}/logo", data=b"<html></html>").status_code == 400
    assert admin.put(f"{admin.api}/logo", data=PNG + bytes(5 * 1024 * 1024)).status_code == 400
    assert admin.put(f"{admin.api}/favicon", data=PNG).status_code == 404
    assert admin.put(admin.api, json={"primary_color": "red"}).status_code == 400
    assert admin.put(admin.api, json={"url": "javascript:alert(1)"}).status_code == 400


def test_only_administrators_change_it(target, admin):
    h = _token(target, "bob")
    assert requests.put(admin.api, headers=h, json={"name": "x"}).status_code == 403
    assert requests.get(admin.api, headers=h).status_code == 403
    assert requests.put(f"{admin.api}/logo", headers=h, data=PNG).status_code == 403
