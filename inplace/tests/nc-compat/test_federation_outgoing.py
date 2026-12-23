"""Federated sharing, step 3: sharing with an account on another server
(``shareType=6``, decision ``nc-federation.md``).

The stand-in peer of ``test_federation_incoming`` plays the other server.
Pinned on both targets: a typed cloud id is offered by the sharee search,
the share is created with the reference's rights and fields, the other
server gets a signed ``POST /ocm/shares`` carrying the share's token,
``shareinfo`` and ``/public.php/webdav`` answer for that token, the other
server's ``SHARE_ACCEPTED`` is taken, its ``SHARE_DECLINED`` removes the
share, and deleting the share tells it ``SHARE_UNSHARED``; with the
reference's refusals for a missing or malformed cloud id and a second share
to the same account.
"""

from __future__ import annotations

import json
import urllib.parse
import uuid

import requests

from test_federation_incoming import _Peer, _send, peer  # noqa: F401  (fixture)

S = "/ocs/v2.php/apps/files_sharing/api/v1/shares"


def _bob(target):
    u = target["users"]["bob"]
    s = requests.Session()
    s.auth = (u["login"], u["app_password"])
    s.headers["OCS-APIRequest"] = "true"
    return s


def _offers(provider_id=None):
    out = []
    for path, headers, body in _Peer.seen:
        if path.endswith("/ocm/shares"):
            b = json.loads(body)
            if provider_id is None or b["providerId"] == provider_id:
                out.append((headers, b))
    return out


def _notes(kind, provider_id):
    return [json.loads(b) for p, _, b in _Peer.seen if p.endswith("/ocm/notifications")
            and json.loads(b)["notificationType"] == kind
            and json.loads(b)["providerId"] == provider_id]


def test_sharing_with_another_server(target, peer):
    base = target["base_url"]
    bob = _bob(target)
    tag = uuid.uuid4().hex[:8]
    folder = f"fed-out-{tag}"
    dav = f"{base}/remote.php/dav/files/bob/{folder}"
    assert bob.request("MKCOL", dav).status_code == 201
    assert bob.put(f"{dav}/a.txt", data=b"aaa").status_code == 201
    who = f"remotebob@{_Peer.url}"
    try:
        r = bob.get(f"{base}/ocs/v2.php/apps/files_sharing/api/v1/sharees",
                    params={"search": who, "itemType": "folder", "format": "json"})
        [remote] = r.json()["ocs"]["data"]["exact"]["remotes"]
        assert remote == {"label": f"remotebob ({_Peer.url})", "uuid": "remotebob",
                          "name": "remotebob", "value": {
                              "shareType": 6, "shareWith": who, "server": _Peer.url,
                              "isTrustedServer": False}}

        # Refusals, with the reference's messages.
        def make(**kw):
            r = bob.post(f"{base}{S}", params={"format": "json"},
                         data={"path": f"/{folder}", "shareType": 6, **kw})
            return r.status_code, r.json()["ocs"]["meta"]["message"]
        assert make() == (404, "Please specify a valid federated account ID")
        assert make(shareWith="nobody") == (403, "Invalid cloud id")

        r = bob.post(f"{base}{S}", params={"format": "json"},
                     data={"path": f"/{folder}", "shareType": 6, "shareWith": who})
        assert r.status_code == 200, r.text
        share = r.json()["ocs"]["data"]
        assert (share["share_type"], share["permissions"], share["share_with"]) == (6, 31, who)
        assert share["share_with_displayname"] == "" and share["is_trusted_server"] is False
        assert share["token"] and "url" not in share
        sid, token = str(share["id"]), share["token"]

        [(headers, offer)] = _offers(sid)
        assert "signature" in headers or "signature-input" in headers
        # The server's own address, which the suite may reach by another name.
        me = urllib.parse.urlsplit(base)
        assert offer["shareWith"] == who and offer["shareType"] == "user"
        assert offer["name"] == folder and offer["resourceType"] == "file"
        assert offer["owner"] == offer["sender"] == offer["sharedBy"]
        assert offer["owner"].startswith("bob@")
        assert offer["owner"].endswith(f":{me.port}") if me.port else True
        assert offer["protocol"]["name"] == "webdav"
        assert offer["protocol"]["options"]["sharedSecret"] == token

        assert make(shareWith=who) == (403, "Failed to create share.")
        listed = bob.get(f"{base}{S}", params={"format": "json", "path": f"/{folder}"})
        assert [x["share_type"] for x in listed.json()["ocs"]["data"]] == [6]

        # What the other server reads with the token.
        info = requests.post(f"{base}/index.php/apps/files_sharing/shareinfo",
                             params={"t": token}, data={"password": "", "depth": "-1"})
        assert info.status_code == 200, info.text
        d = info.json()
        assert d["status"] == "success"
        assert (d["data"]["name"], d["data"]["type"], d["data"]["permissions"]) == (
            folder, "dir", 31)
        [child] = d["data"]["children"]
        assert (child["name"], child["type"], child["permissions"], child["size"]) == (
            "a.txt", "file", 27, 3)
        assert child["parentId"] == d["data"]["id"] and '"' not in child["etag"]
        bad = requests.post(f"{base}/index.php/apps/files_sharing/shareinfo",
                            params={"t": "nope" + tag}, data={"password": "", "depth": "0"})
        assert bad.status_code == 404 and bad.json() == {"data": [], "status": "error"}
        r = requests.request("PROPFIND", f"{base}/public.php/webdav/", auth=(token, ""),
                             headers={"Depth": "1"})
        assert r.status_code == 207 and "a.txt" in r.text

        # The other server's answers.
        secret = {"sharedSecret": token, "message": "Recipient accept the share"}
        r = _send(target, peer, "/ocm/notifications", {
            "notificationType": "SHARE_ACCEPTED", "resourceType": "file", "providerId": sid,
            "notification": secret}, address=f"198.51.100.{int(tag[:2], 16)}")
        assert r.status_code == 201, r.text

        r = bob.delete(f"{base}{S}/{sid}", params={"format": "json"})
        assert r.status_code == 200
        [n] = _notes("SHARE_UNSHARED", sid)
        assert n["notification"]["sharedSecret"] == token
        assert requests.request("PROPFIND", f"{base}/public.php/webdav/", auth=(token, ""),
                                headers={"Depth": "0"}).status_code in (401, 404)

        # Declined: the share is gone here too.
        r = bob.post(f"{base}{S}", params={"format": "json"},
                     data={"path": f"/{folder}/a.txt", "shareType": 6, "shareWith": who})
        assert r.status_code == 200, r.text
        share = r.json()["ocs"]["data"]
        assert share["permissions"] == 19
        r = _send(target, peer, "/ocm/notifications", {
            "notificationType": "SHARE_DECLINED", "resourceType": "file",
            "providerId": str(share["id"]),
            "notification": {"sharedSecret": share["token"],
                             "message": "Recipient declined the share"}},
            address=f"198.51.100.{int(tag[2:4], 16)}")
        assert r.status_code == 201, r.text
        listed = bob.get(f"{base}{S}", params={"format": "json", "path": f"/{folder}/a.txt"})
        assert listed.json()["ocs"]["data"] == []
    finally:
        for x in bob.get(f"{base}{S}", params={"format": "json"}).json()["ocs"]["data"]:
            if x.get("share_type") == 6 and x.get("path", "").startswith(f"/{folder}"):
                bob.delete(f"{base}{S}/{x['id']}", params={"format": "json"})
        bob.delete(dav)
