"""The OCS share API round trip for public links.

The differential scenarios cover listing and creating a link; this pins
what a client does after that: reading the link back on both OCS
versions, filtering by path, changing label, note, password and expiry,
and deleting it. Regression it caught: upstream had no
``files_sharing/api/v1/shares`` at all, so every Nextcloud client's share
sheet failed.
"""

from __future__ import annotations

import requests

UID = "Alice"
V2 = "/ocs/v2.php/apps/files_sharing/api/v1/shares"
V1 = "/ocs/v1.php/apps/files_sharing/api/v1/shares"


def _session(target):
    cred = target["users"][UID]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    s.headers.update({"OCS-APIRequest": "true", "Accept": "application/json"})
    return target["base_url"], s


def test_list_is_an_ocs_list(target):
    base, s = _session(target)
    for path, code in ((V2, 200), (V1, 100)):
        r = s.get(f"{base}{path}", params={"format": "json"})
        assert r.status_code == 200
        body = r.json()["ocs"]
        assert body["meta"]["statuscode"] == code and isinstance(body["data"], list)


def test_public_link_round_trip(target):
    base, s = _session(target)
    files = f"{base}/remote.php/dav/files/{UID}"
    s.request("DELETE", f"{files}/pin-share")
    assert s.request("MKCOL", f"{files}/pin-share").status_code == 201
    assert s.put(f"{files}/pin-share/a.txt", data=b"a").status_code in (201, 204)
    try:
        r = s.post(f"{base}{V2}", params={"format": "json"},
                   data={"path": "/pin-share/a.txt", "shareType": 3, "label": "Team",
                         "expireDate": "2030-01-31"})
        assert r.status_code == 200, r.text
        share = r.json()["ocs"]["data"]
        sid = share["id"]
        # Nextcloud's clients parse a share id as a number (Android's
        # remoteId is a long); Enoiko answered with the share's UUID, which
        # failed ten Behat sharing scenarios on "id is A_NUMBER".
        assert isinstance(sid, str) and sid.isdigit(), sid
        assert (share["share_type"], share["path"], share["item_type"]) == (3, "/pin-share/a.txt", "file")
        assert share["label"] == "Team" and share["expiration"] == "2030-01-31 23:59:59"
        assert share["password"] is None and share["url"].endswith(share["token"])

        # A group that does not exist, as on Nextcloud.
        r = s.post(f"{base}{V2}", params={"format": "json"},
                   data={"path": "/pin-share/a.txt", "shareType": 1, "shareWith": "no-such-group-x"})
        assert r.status_code == 404

        # path filter, and subfiles of the folder.
        r = s.get(f"{base}{V2}", params={"format": "json", "path": "/pin-share/a.txt"})
        assert [d["id"] for d in r.json()["ocs"]["data"]] == [sid]
        r = s.get(f"{base}{V2}", params={"format": "json", "path": "/pin-share", "subfiles": "true"})
        assert [d["id"] for d in r.json()["ocs"]["data"]] == [sid]
        r = s.get(f"{base}{V2}", params={"format": "json", "path": "/pin-share"})
        assert r.json()["ocs"]["data"] == []

        # Edits persist: label, note, password, hide download.
        r = s.put(f"{base}{V2}/{sid}", params={"format": "json"},
                  data={"note": "hi", "password": "Secret-123-pin", "hideDownload": "true"})
        assert r.status_code == 200, r.text
        got = s.get(f"{base}{V1}/{sid}", params={"format": "json"}).json()["ocs"]
        assert got["meta"]["statuscode"] == 100
        one = got["data"][0]
        assert (one["label"], one["note"], one["hide_download"]) == ("Team", "hi", 1)
        assert one["password"]

        # An unknown id is a 404, on v1 inside HTTP 200.
        r = s.get(f"{base}{V2}/00000000-0000-0000-0000-000000000000", params={"format": "json"})
        assert r.status_code == 404
        r = s.get(f"{base}{V1}/00000000-0000-0000-0000-000000000000", params={"format": "json"})
        assert r.status_code == 200 and r.json()["ocs"]["meta"]["statuscode"] == 404
        r = s.get(f"{base}{V2}/987654321", params={"format": "json"})
        assert r.status_code == 404

        assert s.delete(f"{base}{V2}/{sid}", params={"format": "json"}).status_code == 200
        r = s.get(f"{base}{V2}", params={"format": "json", "path": "/pin-share/a.txt"})
        assert r.json()["ocs"]["data"] == []
    finally:
        s.request("DELETE", f"{files}/pin-share")


def test_user_share_round_trip(target):
    """A user share is a role grant: created, listed, narrowed, revoked."""
    base, s = _session(target)
    bob = target["users"]["bob"]["login"]
    files = f"{base}/remote.php/dav/files/{UID}"
    s.request("DELETE", f"{files}/pin-ushare")
    assert s.request("MKCOL", f"{files}/pin-ushare").status_code == 201
    try:
        r = s.post(f"{base}{V2}", params={"format": "json"},
                   data={"path": "/pin-ushare", "shareType": 0, "shareWith": bob, "permissions": 31})
        assert r.status_code == 200, r.text
        share = r.json()["ocs"]["data"]
        sid = share["id"]
        assert isinstance(sid, str) and sid.isdigit(), sid
        assert (share["share_type"], share["share_with"], share["item_type"]) == (0, bob, "folder")
        # Editor: read, update, create, but no delete or reshare upstream.
        assert share["permissions"] & 1 and share["permissions"] & 2

        r = s.get(f"{base}{V2}", params={"format": "json", "path": "/pin-ushare"})
        assert [d["id"] for d in r.json()["ocs"]["data"]] == [sid]

        # Narrowed to read-only.
        r = s.put(f"{base}{V2}/{sid}", params={"format": "json"}, data={"permissions": 1})
        assert r.status_code == 200, r.text
        sid = r.json()["ocs"]["data"]["id"]
        assert sid.isdigit(), sid
        one = s.get(f"{base}{V2}/{sid}", params={"format": "json"}).json()["ocs"]["data"][0]
        assert one["permissions"] == 1

        # Nobody but the two of them can read or revoke it.
        other = requests.Session()
        other.auth = (target["users"]["admin"]["login"], target["users"]["admin"]["app_password"])
        other.headers.update({"OCS-APIRequest": "true", "Accept": "application/json"})
        assert other.get(f"{base}{V2}/{sid}", params={"format": "json"}).status_code == 404
        assert other.delete(f"{base}{V2}/{sid}", params={"format": "json"}).status_code in (403, 404)

        # Unknown recipients are not found, as Nextcloud answers.
        r = s.post(f"{base}{V2}", params={"format": "json"},
                   data={"path": "/pin-ushare", "shareType": 0, "shareWith": "nobody-here"})
        assert r.status_code == 404

        assert s.delete(f"{base}{V2}/{sid}", params={"format": "json"}).status_code == 200
        r = s.get(f"{base}{V2}", params={"format": "json", "path": "/pin-ushare"})
        assert r.json()["ocs"]["data"] == []
    finally:
        s.request("DELETE", f"{files}/pin-ushare")


def test_home_folder_cannot_be_shared(target):
    """Nextcloud refuses to share the home folder itself (an empty path or
    "/") with 403; Enoiko answered 404 "Please specify a file or folder
    path"."""
    base, s = _session(target)
    for path in ("/", ""):
        r = s.post(f"{base}{V2}", params={"format": "json"}, data={"path": path, "shareType": 3})
        meta = r.json()["ocs"]["meta"]
        assert (r.status_code, meta["message"]) == (403, "You cannot share your home folder.")
