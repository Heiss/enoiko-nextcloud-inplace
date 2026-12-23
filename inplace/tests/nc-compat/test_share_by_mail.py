"""Shares by mail (``shareType=4``) are made and listed like on Nextcloud.

The share sheet of the web UI and of the apps offers "share by mail" when
an address is typed; that is ``POST shares`` with ``shareType=4``.
Regression it would catch: the server answered 400 "only user shares and
public links" (decision ``nc-share-by-mail.md``). Runs against the
reference too.
"""

from __future__ import annotations

import json
import uuid

import requests

OCS = {"OCS-APIRequest": "true"}
API = "/ocs/v2.php/apps/files_sharing/api/v1/shares"


def _bob(target):
    cred = target["users"]["bob"]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    return s


def _meta(r):
    return r.json()["ocs"]["meta"]


def test_share_by_mail(target):
    base = target["base_url"]
    bob = _bob(target)
    name = f"mail-{uuid.uuid4().hex[:8]}.txt"
    dav = f"{base}/remote.php/dav/files/bob/{name}"
    assert bob.put(dav, data=b"hello").status_code == 201
    post = f"{base}{API}?format=json"

    def create(**extra):
        return bob.post(post, headers=OCS, data={"path": f"/{name}", "shareType": 4, **extra})

    r = create()
    assert r.status_code == 403 and _meta(r)["message"] == "Share recipient should not be empty"
    r = create(shareWith="notanemail")
    assert r.status_code == 404 and _meta(r)["message"] == "Please specify a valid email address"

    r = create(shareWith="carol@example.com", note="for you")
    assert r.status_code == 200, r.text
    d = r.json()["ocs"]["data"]
    assert (d["share_type"], d["share_with"], d["share_with_displayname"]) == (
        4, "carol@example.com", "carol@example.com")
    assert d["mail_send"] == 1 and d["send_password_by_talk"] is False
    assert d["note"] == "for you" and d["token"] and "url" not in d
    sid = d["id"]

    # The same file to the same address again is refused.
    r = create(shareWith="carol@example.com")
    assert r.status_code == 403 and _meta(r)["message"] == "Failed to create share."

    r = bob.get(f"{post}&path=/{name}", headers=OCS)
    listed = [s for s in r.json()["ocs"]["data"] if s["id"] == sid]
    assert len(listed) == 1
    assert (listed[0]["share_type"], listed[0]["share_with"]) == (4, "carol@example.com")
    assert "url" not in listed[0]

    r = bob.put(f"{base}{API}/{sid}?format=json", headers=OCS, data={"note": "changed"})
    assert r.status_code == 200
    d = r.json()["ocs"]["data"]
    assert (d["share_type"], d["note"]) == (4, "changed")

    assert bob.delete(f"{base}{API}/{sid}?format=json", headers=OCS).status_code == 200
    bob.request("DELETE", dav)


def test_send_again_and_to_several(target):
    """Regression it would catch: "Resend" in a client was a 404, and of
    several addresses pasted at once only the first was kept."""
    base = target["base_url"]
    bob = _bob(target)
    name = f"mail-{uuid.uuid4().hex[:8]}.txt"
    dav = f"{base}/remote.php/dav/files/bob/{name}"
    assert bob.put(dav, data=b"hello").status_code == 201
    shares = f"{base}{API}"
    emails = [{"scope": "shareWith", "key": "emails",
               "value": ["erin@example.com", "frank@example.com"]}]

    def create(**data):
        r = bob.post(f"{shares}?format=json", headers=OCS, data={"path": f"/{name}", **data})
        assert r.status_code == 200, r.text
        return r.json()["ocs"]["data"]

    def send(sid):
        r = bob.post(f"{shares}/{sid}/send-email?format=json", headers=OCS, data={"password": ""})
        return r.status_code, _meta(r)["message"]

    d = create(shareType=4, shareWith="erin@example.com", attributes=json.dumps(emails))
    assert d["share_with"] == "erin@example.com"
    assert json.loads(d["attributes"])[0]["value"] == emails[0]["value"]
    assert send(d["id"]) == (200, "OK")
    link = create(shareType=3)
    # A link has nobody to write to, which is no error.
    assert send(link["id"]) == (200, "OK")
    assert send("987654321")[0] == 404
    for sid in (d["id"], link["id"]):
        assert bob.delete(f"{shares}/{sid}?format=json", headers=OCS).status_code == 200
    bob.request("DELETE", dav)
