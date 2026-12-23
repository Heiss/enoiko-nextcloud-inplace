"""Federated sharing, step 2: shares another server makes with an account
here (decision ``nc-federation.md``).

A stand-in peer on this machine publishes OCM discovery with its own key
and signs its requests as Nextcloud does (draft-cavage, ``rsa-sha512``).
Pinned on both targets: a signed share becomes a pending remote share,
accepting it tells the sender ``SHARE_ACCEPTED`` signed by the target's
published key, the sender's ``SHARE_UNSHARED`` removes it, declining tells
``SHARE_DECLINED``; and the refusals for an unsigned request, an unknown
recipient and a cloud id on another host than the signer's.

The reference allows five federation requests per address in twenty
minutes (``FederationRateLimit``) and this test makes five, so a second
run against it within twenty minutes answers 429. It reaches the stand-in
only while ``allow_local_remote_servers`` is set, which the test sets and
removes.
"""

from __future__ import annotations

import base64
import email.utils
import hashlib
import http.server
import json
import os
import re
import subprocess
import threading
import time
import urllib.parse
import uuid

import pytest
import requests
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import padding, rsa

SIGNED = "(request-target) content-length date digest host"
RS = "/ocs/v2.php/apps/files_sharing/api/v1/remote_shares"


class _Peer(http.server.BaseHTTPRequestHandler):
    url = ""
    pem = ""
    seen: list = []

    def do_GET(self):
        if self.path.startswith(("/.well-known/ocm", "/ocm-provider")):
            body = json.dumps({
                "enabled": True,
                "apiVersion": "1.0-proposal1",
                "version": "1.1.2",
                "endPoint": f"{_Peer.url}/ocm",
                "publicKey": {"keyId": f"{_Peer.url}/ocm#signature", "publicKeyPem": _Peer.pem},
                "resourceTypes": [{"name": "file", "shareTypes": ["user"],
                                   "protocols": {"webdav": "/public.php/webdav/"}}],
                "capabilities": ["notifications", "shares"],
            }).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        else:
            self.send_response(404)
            self.end_headers()

    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("content-length") or 0))
        _Peer.seen.append((self.path, {k.lower(): v for k, v in self.headers.items()}, body))
        self.send_response(201)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", "2")
        self.end_headers()
        self.wfile.write(b"[]")

    def log_message(self, *a):
        pass


@pytest.fixture
def peer(target):
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    srv = http.server.ThreadingHTTPServer(("0.0.0.0", 0), _Peer)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    nc = target.get("target") != "enoiko"
    container = os.environ.get("NC_REF_CONTAINER", "nc-compat-ref")
    occ = ["docker", "exec", "-u", "www-data", container, "php", "occ"]
    if nc:
        subprocess.run([*occ, "config:system:set", "allow_local_remote_servers",
                        "--type=boolean", "--value=true"], check=True, capture_output=True)
        host = subprocess.run(["docker", "inspect", "-f",
                               "{{range .NetworkSettings.Networks}}{{.Gateway}}{{end}}", container],
                              check=True, capture_output=True, text=True).stdout.strip()
    else:
        host = "127.0.0.1"
    _Peer.url = f"http://{host}:{srv.server_address[1]}"
    _Peer.pem = key.public_key().public_bytes(
        serialization.Encoding.PEM, serialization.PublicFormat.SubjectPublicKeyInfo).decode()
    _Peer.seen = []
    yield key
    srv.shutdown()
    if nc:
        subprocess.run([*occ, "config:system:delete", "allow_local_remote_servers"],
                       capture_output=True)


def _send(target, key, path, obj, sign=True, address=None):
    base = target["base_url"]
    body = json.dumps(obj).encode()
    host = urllib.parse.urlsplit(base).netloc
    h = {
        "Content-Type": "application/json",
        "Date": email.utils.formatdate(usegmt=True),
        "Digest": "SHA-512=" + base64.b64encode(hashlib.sha512(body).digest()).decode(),
    }
    if address:
        # Enoiko trusts the suite's forwarded address (run.sh), so a test
        # past the five-per-address limit comes "from" elsewhere.
        h["X-Forwarded-For"] = address
    if sign:
        values = {"content-length": str(len(body)), "date": h["Date"], "digest": h["Digest"],
                  "host": host}
        text = "\n".join(f"(request-target): post {path}" if n == "(request-target)"
                         else f"{n}: {values[n]}" for n in SIGNED.split())
        sig = base64.b64encode(key.sign(text.encode(), padding.PKCS1v15(), hashes.SHA512()))
        h["Signature"] = (f'keyId="{_Peer.url}/ocm#signature",algorithm="rsa-sha512",'
                          f'headers="{SIGNED}",signature="{sig.decode()}"')
    return requests.post(base + path, data=body, headers=h)


def _share(target, uid, name, provider_id, secret, owner_host=None):
    me = urllib.parse.urlsplit(target["base_url"]).netloc
    owner = f"carol@{owner_host or _Peer.url}"
    return {
        "shareWith": f"{uid}@{me}", "shareType": "user", "name": name,
        "resourceType": "file", "description": "", "providerId": provider_id,
        "owner": owner, "ownerDisplayName": "Carol", "sharedBy": owner,
        "sharedByDisplayName": "Carol", "sender": owner, "senderDisplayName": "Carol",
        "protocol": {"name": "webdav", "options": {
            "sharedSecret": secret,
            "permissions": "{http://open-cloud-mesh.org/ns}share-permissions"}},
    }


def _alice(target):
    u = target["users"]["Alice"]
    s = requests.Session()
    s.auth = (u["login"], u["app_password"])
    s.headers["OCS-APIRequest"] = "true"
    return s, u["login"]


def _told(kind, provider_id, secret, wait=10.0):
    end = time.time() + wait
    while time.time() < end:
        for path, headers, body in _Peer.seen:
            if path.endswith("/ocm/notifications"):
                n = json.loads(body)
                if n["notificationType"] == kind and n["providerId"] == provider_id:
                    assert n["notification"]["sharedSecret"] == secret
                    assert "signature" in headers or "signature-input" in headers
                    return headers, body
        time.sleep(0.2)
    raise AssertionError(f"{kind} never reached the sender: {[p for p, _, _ in _Peer.seen]}")


def _pending(s, base, name):
    rows = s.get(f"{base}{RS}/pending", params={"format": "json"}).json()["ocs"]["data"]
    return [r for r in rows if r["name"] == f"/{name}"]


def test_incoming_share_lifecycle(target, peer):
    s, uid = _alice(target)
    base = target["base_url"]
    tag = uuid.uuid4().hex[:8]
    a_id, a_secret, a_name = f"a{tag}", f"sa{tag}", f"fed-a-{tag}"
    r = _send(target, peer, "/ocm/shares", _share(target, uid, a_name, a_id, a_secret))
    assert r.status_code == 201, r.text
    assert r.json()["recipientUserId"] == uid
    try:
        [row] = _pending(s, base, a_name)
        assert row["remote"] == _Peer.url + "/"
        assert row["remote_id"] == a_id and row["owner"] == "Carol" and row["user"] == uid
        assert row["accepted"] == 0
        assert row["mountpoint"] == f"{{{{TemporaryMountPointName#/{a_name}}}}}"
        notes = s.get(f"{base}/ocs/v2.php/apps/notifications/api/v2/notifications",
                      params={"format": "json"}).json()["ocs"]["data"]
        [note] = [n for n in notes if n["object_type"] == "remote_share"
                  and n["object_id"] == row["id"]]
        assert note["app"] == "files_sharing"
        assert note["subjectRich"] == "You received {share} as a remote share from {user}"
        assert note["subjectRichParameters"]["share"] == {
            "type": "pending-federated-share", "id": row["id"], "name": a_name}
        assert note["subjectRichParameters"]["user"]["name"] == f"carol@{_Peer.url}"
        assert note["subject"] == f"You received {a_name} as a remote share from @carol@{_Peer.url}"
        # The server's own address, which the suite may reach by another name.
        link = f"{RS}/pending/{row['id']}"
        assert [(a["label"], a["type"], a["primary"], urllib.parse.urlsplit(a["link"]).path)
                for a in note["actions"]] == [
            ("Accept", "POST", True, link), ("Decline", "DELETE", False, link)]

        r = s.post(f"{base}{RS}/pending/{row['id']}", params={"format": "json"})
        assert r.status_code == 200 and r.json()["ocs"]["data"] == []
        _told("SHARE_ACCEPTED", a_id, a_secret)
        accepted = s.get(f"{base}{RS}", params={"format": "json"}).json()["ocs"]["data"]
        [mine] = [x for x in accepted if x["remote_id"] == a_id]
        assert mine["accepted"] == 1 and mine["mountpoint"] == f"/{a_name}"
        notes = s.get(f"{base}/ocs/v2.php/apps/notifications/api/v2/notifications",
                      params={"format": "json"}).json()["ocs"]["data"]
        assert not [n for n in notes if n["object_type"] == "remote_share"
                    and n["object_id"] == row["id"]], "answered, so the notification is gone"

        r = _send(target, peer, "/ocm/notifications", {
            "notificationType": "SHARE_UNSHARED", "resourceType": "file", "providerId": a_id,
            "notification": {"sharedSecret": a_secret, "message": "file is no longer shared with you"}})
        assert r.status_code == 201 and r.json() == [], r.text
        accepted = s.get(f"{base}{RS}", params={"format": "json"}).json()["ocs"]["data"]
        assert not [x for x in accepted if x["remote_id"] == a_id]
    finally:
        for x in _pending(s, base, a_name):
            s.delete(f"{base}{RS}/pending/{x['id']}", params={"format": "json"})

    b_id, b_secret, b_name = f"b{tag}", f"sb{tag}", f"fed-b-{tag}"
    r = _send(target, peer, "/ocm/shares", _share(target, uid, b_name, b_id, b_secret))
    assert r.status_code == 201, r.text
    [row] = _pending(s, base, b_name)
    r = s.delete(f"{base}{RS}/pending/{row['id']}", params={"format": "json"})
    assert r.status_code == 200
    _told("SHARE_DECLINED", b_id, b_secret)
    assert not _pending(s, base, b_name)
    r = s.post(f"{base}{RS}/pending/{row['id']}", params={"format": "json"})
    assert r.status_code == 404
    assert r.json()["ocs"]["meta"]["message"] == "Wrong share ID, share does not exist."

    # Refusals, each with the reference's message.
    r = _send(target, peer, "/ocm/shares",
              _share(target, "nobody-" + tag, "x", "c" + tag, "s"))
    assert r.status_code == 400
    assert re.fullmatch(rf'User "nobody-{tag}" does not exists at .+', r.json()["message"])
    r = _send(target, peer, "/ocm/shares",
              _share(target, uid, "x", "d" + tag, "s", owner_host="http://evil.example"))
    assert r.status_code == 400
    assert r.json()["message"].startswith("claimed origin evil.example does not match signed origin")
    r = _send(target, peer, "/ocm/shares", _share(target, uid, "x", "e" + tag, "s"), sign=False)
    assert r.status_code == 400
    assert r.json()["message"] == "instance is supposed to sign its request"


def test_accept_tells_the_sender_with_a_signature_by_the_published_key(target, peer):
    """The ``SHARE_ACCEPTED`` the stand-in got verifies with the key the
    target publishes: what this server signs, a peer can check."""
    if target.get("target") != "enoiko":
        return  # the reference signs with RFC 9421 or its own key; its format is pinned in Rust
    from cryptography.hazmat.primitives.serialization import load_pem_public_key

    s, uid = _alice(target)
    base = target["base_url"]
    tag = uuid.uuid4().hex[:8]
    pid, secret, name = f"v{tag}", f"sv{tag}", f"fed-v-{tag}"
    r = _send(target, peer, "/ocm/shares", _share(target, uid, name, pid, secret),
              address=f"198.51.100.{int(tag[:2], 16)}")
    assert r.status_code == 201, r.text
    [row] = _pending(s, base, name)
    s.post(f"{base}{RS}/pending/{row['id']}", params={"format": "json"})
    headers, body = _told("SHARE_ACCEPTED", pid, secret)
    params = dict(re.findall(r'(\w+)="([^"]*)"', headers["signature"]))
    d = requests.get(base + "/.well-known/ocm").json()
    assert params["keyId"] == d["publicKey"]["keyId"]
    assert headers["digest"] == "SHA-512=" + base64.b64encode(hashlib.sha512(body).digest()).decode()
    text = "\n".join("(request-target): post /ocm/notifications" if n == "(request-target)"
                     else f"{n}: {headers[n]}" for n in params["headers"].split())
    load_pem_public_key(d["publicKey"]["publicKeyPem"].encode()).verify(
        base64.b64decode(params["signature"]), text.encode(), padding.PKCS1v15(), hashes.SHA512())
    s.delete(f"{base}{RS}/{row['id']}", params={"format": "json"})
