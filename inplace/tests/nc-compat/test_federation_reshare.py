"""Federated sharing, step 4: resharing (decision ``nc-federation.md``).

Only the owner's server holds a federated share. A user who received one
and shares it on with an account on a third server asks the owner's server
(``REQUEST_RESHARE``), which makes the share in that user's name and
offers it to the third server itself.

Pinned on both targets, the owner's half: the share another server asks
for is offered with that server's user as the sender, answers ``{token,
providerId}``, is listed only among the reshares of its path, is withdrawn
by ``RESHARE_UNDO`` and survives the share it came from; deleting it tells
both other servers; and the reference's refusals.

Pinned on Enoiko, the resharer's half: sharing the root of a mounted
federated share with a cloud id asks its owner's server, lists the answer
and taking it back tells the recipient's server and the owner's. The
reference in this sandbox cannot mount a share from an http server (see
``test_federation_incoming``), so that half follows Nextcloud's code.
"""

from __future__ import annotations

import json
import urllib.parse
import uuid

import requests

from test_federation_incoming import (  # noqa: F401  (fixture)
    RS, _alice, _Peer, _pending, _send, _share, peer,
)
from test_federation_outgoing import _bob, _notes, _offers

S = "/ocs/v2.php/apps/files_sharing/api/v1/shares"
N = "/ocm/notifications"


def _note(kind, provider_id, n):
    return {"notificationType": kind, "resourceType": "file", "providerId": provider_id,
            "notification": n}


def test_owner_makes_the_reshare_another_server_asks_for(target, peer):
    base = target["base_url"]
    bob = _bob(target)
    tag = uuid.uuid4().hex[:8]
    name = f"fed-rs-{tag}.txt"
    dav = f"{base}/remote.php/dav/files/bob/{name}"
    assert bob.put(dav, data=b"reshare me").status_code == 201
    who = f"remotebob@{_Peer.url}"
    dave = f"dave@{_Peer.url}"
    try:
        r = bob.post(f"{base}{S}", params={"format": "json"},
                     data={"path": f"/{name}", "shareType": 6, "shareWith": who})
        assert r.status_code == 200, r.text
        sid, token = str(r.json()["ocs"]["data"]["id"]), r.json()["ocs"]["data"]["token"]
        [(_, first)] = _offers(sid)

        def ask(n):
            return _send(target, peer, N, _note("REQUEST_RESHARE", sid, n))

        # Refusals, with the reference's answers.
        r = ask({"sharedSecret": token, "senderId": "70", "shareType": 6})
        assert r.status_code == 400
        assert r.json() == {"message": "RESOURCE_NOT_FOUND",
                            "validationErrors": [{"name": "shareWith", "message": "NOT_FOUND"}]}
        r = ask({"sharedSecret": "nope", "shareWith": dave, "senderId": "71", "shareType": 6})
        assert (r.status_code, r.json()) == (403, {"message": "RESOURCE_NOT_FOUND"})
        r = ask({"sharedSecret": token, "shareWith": first["owner"], "senderId": "72",
                 "shareType": 6})
        assert r.status_code == 400 and r.json()["message"].startswith("Internal error at ")

        r = ask({"sharedSecret": token, "shareWith": dave, "senderId": "77", "shareType": 6,
                 "message": "Ask owner to reshare the file"})
        assert r.status_code == 201, r.text
        a = r.json()
        assert set(a) == {"token", "providerId"} and a["token"] != token
        [(_, offer)] = _offers(str(a["providerId"]))
        assert offer["shareWith"] == dave and offer["name"] == name
        assert offer["owner"] == first["owner"]
        assert offer["sharedBy"] == offer["sender"] == who
        assert offer["sharedByDisplayName"] == offer["senderDisplayName"] == who
        assert offer["protocol"]["options"]["sharedSecret"] == a["token"]

        # Listed as the asking user's, and only among the reshares.
        def listed(**q):
            r = bob.get(f"{base}{S}", params={"format": "json", "path": f"/{name}", **q})
            return {str(x["id"]): x for x in r.json()["ocs"]["data"]}
        assert set(listed()) == {sid}
        both = listed(reshares="true")
        assert set(both) == {sid, str(a["providerId"])}
        rs = both[str(a["providerId"])]
        assert (rs["share_type"], rs["uid_owner"], rs["displayname_owner"]) == (6, who, who)
        assert (rs["share_with"], rs["permissions"], rs["token"]) == (dave, 19, a["token"])
        assert rs["uid_file_owner"] == "bob"

        # The asking server withdraws it.
        r = _send(target, peer, N, _note("RESHARE_UNDO", str(a["providerId"]),
                                         {"sharedSecret": "nope"}))
        assert (r.status_code, r.json()) == (403, {"message": "RESOURCE_NOT_FOUND"})
        r = _send(target, peer, N, _note("RESHARE_UNDO", str(a["providerId"]),
                                         {"sharedSecret": a["token"],
                                          "message": "reshare was revoked"}))
        assert (r.status_code, r.json()) == (201, [])
        assert set(listed(reshares="true")) == {sid}

        # A reshare outlives the share it came from; deleting it tells the
        # recipient's server and the asking one.
        r = ask({"sharedSecret": token, "shareWith": dave, "senderId": "78", "shareType": 6})
        assert r.status_code == 201, r.text
        b = r.json()
        assert bob.delete(f"{base}{S}/{sid}", params={"format": "json"}).status_code == 200
        assert set(listed(reshares="true")) == {str(b["providerId"])}
        r = bob.delete(f"{base}{S}/{b['providerId']}", params={"format": "json"})
        assert r.status_code == 200
        [n] = _notes("SHARE_UNSHARED", str(b["providerId"]))
        assert n["notification"]["sharedSecret"] == b["token"]
        [n] = _notes("RESHARE_UNDO", "78")
        assert n["notification"]["sharedSecret"] == b["token"]
        assert listed(reshares="true") == {}
    finally:
        for x in bob.get(f"{base}{S}", params={"format": "json", "path": f"/{name}",
                                                "reshares": "true"}).json()["ocs"]["data"]:
            bob.delete(f"{base}{S}/{x['id']}", params={"format": "json"})
        bob.delete(dav)


def test_resharing_a_mounted_share_asks_its_owner(target, peer):
    if target.get("target") != "enoiko":
        return
    s, uid = _alice(target)
    base = target["base_url"]
    tag = uuid.uuid4().hex[:8]
    bob = _bob(target)
    src = f"fed-rsrc-{tag}"
    bdav = f"{base}/remote.php/dav/files/bob/{src}"
    assert bob.request("MKCOL", bdav).status_code == 201
    r = bob.post(f"{base}{S}", params={"format": "json"},
                 data={"path": f"/{src}", "shareType": 3, "permissions": 31})
    assert r.status_code == 200, r.text
    link = r.json()["ocs"]["data"]
    pid, name = f"r{tag}", f"fed-r-{tag}"
    r = _send(target, peer, "/ocm/shares", _share(target, uid, name, pid, link["token"]),
              address=f"198.51.100.{int(tag[:2], 16)}")
    assert r.status_code == 201, r.text
    [row] = _pending(s, base, name)
    assert s.post(f"{base}{RS}/pending/{row['id']}", params={"format": "json"}).status_code == 200
    dave = f"dave@{_Peer.url}"
    owner = "Carol@" + urllib.parse.urlsplit(_Peer.url).netloc
    try:
        r = s.post(f"{base}{S}", params={"format": "json"},
                   data={"path": f"/{name}", "shareType": 6, "shareWith": dave})
        assert r.status_code == 200, r.text
        mine = r.json()["ocs"]["data"]
        [ask] = [json.loads(b) for p, _, b in _Peer.seen if p.endswith(N)
                 and json.loads(b)["notificationType"] == "REQUEST_RESHARE"]
        assert ask["providerId"] == pid
        n = ask["notification"]
        assert (n["sharedSecret"], n["shareWith"], n["shareType"]) == (link["token"], dave, 6)
        assert n["senderId"] == str(mine["id"])
        assert (mine["share_type"], mine["share_with"], mine["path"]) == (6, dave, f"/{name}")
        assert (mine["uid_file_owner"], mine["token"]) == (owner, f"tok-{mine['id']}"[:32])
        assert mine["permissions"] == 31 and mine["is-mount-root"] is True

        listed = s.get(f"{base}{S}", params={"format": "json", "path": f"/{name}"})
        assert [str(x["id"]) for x in listed.json()["ocs"]["data"]] == [str(mine["id"])]
        one = s.get(f"{base}{S}/{mine['id']}", params={"format": "json"})
        assert one.json()["ocs"]["data"][0]["share_with"] == dave
        again = s.post(f"{base}{S}", params={"format": "json"},
                       data={"path": f"/{name}", "shareType": 6, "shareWith": dave})
        assert again.status_code == 403

        assert s.delete(f"{base}{S}/{mine['id']}", params={"format": "json"}).status_code == 200
        provider = f"p-{mine['id']}"
        [n] = _notes("SHARE_UNSHARED", provider)
        assert n["notification"]["sharedSecret"] == mine["token"]
        [n] = _notes("RESHARE_UNDO", provider)
        assert n["notification"]["sharedSecret"] == mine["token"]
        listed = s.get(f"{base}{S}", params={"format": "json", "path": f"/{name}"})
        assert listed.json()["ocs"]["data"] == []
    finally:
        s.delete(f"{base}/remote.php/dav/files/{uid}/{name}")
        bob.delete(f"{base}{S}/{link['id']}", params={"format": "json"})
        bob.delete(bdav)
