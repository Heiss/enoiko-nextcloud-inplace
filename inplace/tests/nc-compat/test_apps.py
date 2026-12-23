"""The app menu, app lists, people picker, app pictures and old page addresses.

Regression it caught: all of these answered 404, so the desktop client's
"Apps" menu stayed empty, the icons of activities and notifications were
broken pictures, and bookmarks of Nextcloud's pages led nowhere. Measured on
the 35.0.4 reference; ``--target-file .work/nextcloud.json`` runs the file
against it.
"""

from __future__ import annotations

import re

import pytest
import requests

from test_share_mounts import OCS, _session

NS = "/ocs/v2.php"


def _get(target, uid, path, **kw):
    s, _ = _session(target, uid)
    return s.get(f"{target['base_url']}{path}", headers={**OCS, "Accept": "application/json"}, **kw)


def _data(r):
    assert r.status_code == 200, r.text
    return r.json()["ocs"]["data"]


def _password(target, uid, path):
    cred = target["users"][uid]
    return requests.get(f"{target['base_url']}{path}", auth=(cred["login"], cred["password"]),
                        headers={**OCS, "Accept": "application/json"})


def test_the_app_menu_names_the_apps(target):
    apps = {e["id"]: e for e in _data(_get(target, "bob", f"{NS}/core/navigation/apps"))}
    assert {"files", "photos", "calendar", "contacts", "activity", "notes"} <= set(apps)
    files = apps["files"]
    assert files == {**files, "order": -99, "href": "/apps/files/", "type": "link", "app": "files",
                     "icon": "/apps/files/img/app.svg", "name": "Files", "active": False,
                     "unread": 0, "classes": ""}
    absolute = _data(_get(target, "bob", f"{NS}/core/navigation/apps?absolute=true"))
    assert all(re.match(r"https?://[^/]+/apps/", e["href"]) for e in absolute)


def test_the_settings_menu_depends_on_the_role(target):
    bob = {e["id"]: e for e in _data(_get(target, "bob", f"{NS}/core/navigation/settings"))}
    assert bob["profile"]["href"] == "/u/bob"
    assert bob["settings_personal"]["name"] == "Settings"
    assert "settings_administration" not in bob
    admin = {e["id"]: e for e in _data(_get(target, "admin", f"{NS}/core/navigation/settings"))}
    assert admin["settings_personal"]["name"] == "Personal settings"
    assert admin["core_users"]["href"] == "/settings/users"
    assert admin["settings_administration"]["href"] == "/settings/admin"


def test_every_picture_of_the_menus_is_there(target):
    for menu in ("apps", "settings"):
        for e in _data(_get(target, "admin", f"{NS}/core/navigation/{menu}")):
            if not e["icon"]:
                continue
            r = requests.get(target["base_url"] + e["icon"])
            assert r.status_code == 200, e["icon"]
            assert r.headers["content-type"].startswith("image/svg+xml")


@pytest.mark.parametrize("page", [
    "/apps/calendar/", "/apps/calendar/dayGridMonth/now", "/apps/contacts", "/apps/photos/",
    "/apps/photos/albums/x", "/apps/notes", "/apps/activity", "/settings/user",
    "/settings/user/security", "/settings/admin", "/settings/users"])
def test_old_page_addresses_lead_to_a_page(target, page):
    """The reference sends a browser that is not signed in to its login
    page; here the page itself asks for the sign-in."""
    r = requests.get(target["base_url"] + page, allow_redirects=False,
                     headers={"Accept": "text/html"})
    assert r.status_code in (302, 303, 307), r.status_code
    if target.get("target") == "enoiko":
        assert not re.match(r"(https?:)?//", r.headers["location"])


def test_the_provisioning_api_lists_the_apps(target):
    apps = _data(_password(target, "admin", f"{NS}/cloud/apps?filter=enabled"))["apps"]
    assert {"files", "files_sharing", "calendar", "provisioning_api"} <= set(apps)
    one = _data(_password(target, "admin", f"{NS}/cloud/apps/files_sharing"))
    assert (one["id"], one["name"]) == ("files_sharing", "File sharing")
    r = _password(target, "admin", f"{NS}/cloud/apps/nothing_like_it")
    assert (r.status_code, r.json()["ocs"]["meta"]["statuscode"]) == (404, 998)
    r = _password(target, "admin", f"{NS}/cloud/apps?filter=odd")
    assert (r.status_code, r.json()["ocs"]["meta"]["statuscode"]) == (400, 101)
    assert _get(target, "bob", f"{NS}/cloud/apps").status_code == 403


def test_nobody_administers_a_group(target):
    assert _data(_password(target, "admin", f"{NS}/cloud/users/bob/subadmins")) == []
    assert _data(_password(target, "admin", f"{NS}/cloud/groups/admin/subadmins")) == []
    r = _password(target, "admin", f"{NS}/cloud/users/nobody-here/subadmins")
    assert r.status_code == 404
    r = _password(target, "admin", f"{NS}/cloud/groups/nothing-here/subadmins")
    assert (r.status_code, r.json()["ocs"]["meta"]["statuscode"]) == (400, 101)
    assert _get(target, "bob", f"{NS}/cloud/users/bob/subadmins").status_code == 403


def test_people_are_suggested_as_one_types(target):
    path = f"{NS}/core/autocomplete/get"
    found = _data(_get(target, "bob", path, params={"search": "alic", "itemType": "files",
                                                    "shareTypes[]": "0"}))
    alice = next(e for e in found if e["id"] == "Alice")
    assert set(alice) == {"id", "label", "icon", "source", "status", "subline",
                          "shareWithDisplayNameUnique"}
    assert (alice["source"], alice["icon"]) == ("users", "icon-user")
    # Nobody is offered themselves, and a request must say what it looks for.
    assert _data(_get(target, "bob", path, params={"search": "bob"})) == []
    assert _get(target, "bob", path).status_code == 400


def test_the_ocs_config_names_the_version(target):
    r = requests.get(f"{target['base_url']}/ocs/v1.php/config?format=json", headers=OCS)
    assert r.status_code == 200
    data = r.json()["ocs"]["data"]
    assert (data["version"], data["website"], data["contact"]) == ("1.7", "Nextcloud", "")
