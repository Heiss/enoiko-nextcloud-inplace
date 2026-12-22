"""Push notifications reach the phones as Nextcloud's notifications app sends them.

The Android and iOS apps show a notification only when it is pushed
through the push proxy. Regression it would catch: Enoiko answered the
registration with an empty object and never pushed, so the phones stayed
silent after the move (decision ``nc-push.md``). Pins the registration
(answer shape, the signature the proxy checks, the refusals) on both
servers, and on Enoiko the hand-over to a stand-in proxy: the payload
decrypts with the device key, the signature verifies with the account key,
reading the notification withdraws it, and a device the proxy reports
unknown is dropped.
"""

from __future__ import annotations

import base64
import hashlib
import json
import threading
import time
import uuid
from http.server import BaseHTTPRequestHandler, HTTPServer
from urllib.parse import parse_qs

import pytest
import requests
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import padding, rsa, utils

# Nextcloud encrypts push subjects with PHP's OPENSSL_PKCS1_OAEP_PADDING
# (`push_encryption_padding` defaults to OAEP): SHA-1 hash and MGF1.
OAEP = padding.OAEP(mgf=padding.MGF1(hashes.SHA1()), algorithm=hashes.SHA1(), label=None)

PUSH = "/ocs/v2.php/apps/notifications/api/v2/push"
NOTIFS = "/ocs/v2.php/apps/notifications/api/v2/notifications"
OCS = {"OCS-APIRequest": "true"}
PROXY = "https://push-notifications.nextcloud.com/"


def _session(target, uid):
    cred = target["users"][uid]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    s.headers.update(OCS)
    return s


def _device():
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    pem = key.public_key().public_bytes(
        serialization.Encoding.PEM, serialization.PublicFormat.SubjectPublicKeyInfo
    ).decode()
    return key, pem


def _register(s, base, pem, proxy=PROXY, token=None):
    token_hash = hashlib.sha512((token or uuid.uuid4().hex).encode()).hexdigest()
    return s.post(
        f"{base}{PUSH}",
        params={"format": "json"},
        data={"pushTokenHash": token_hash, "devicePublicKey": pem, "proxyServer": proxy},
    )


def _verify(public_pem, signature_b64, data=None, digest=None):
    public = serialization.load_pem_public_key(public_pem.encode())
    if digest is not None:
        public.verify(
            base64.b64decode(signature_b64), digest, padding.PKCS1v15(), utils.Prehashed(hashes.SHA512())
        )
    else:
        public.verify(base64.b64decode(signature_b64), data, padding.PKCS1v15(), hashes.SHA512())


def test_registration(target):
    base = target["base_url"]
    s = _session(target, "bob")
    _, pem = _device()
    r = _register(s, base, pem)
    assert r.status_code == 201, r.text
    data = r.json()["ocs"]["data"]
    assert data["publicKey"].startswith("-----BEGIN PUBLIC KEY-----\n")
    ident = base64.b64decode(data["deviceIdentifier"])
    assert len(ident) == 64
    # What the proxy checks: the account key signed the identity whose
    # SHA-512 the device identifier is.
    _verify(data["publicKey"], data["signature"], digest=ident)

    r = s.delete(f"{base}{PUSH}", params={"format": "json"})
    assert r.status_code == 202, r.text
    r = s.delete(f"{base}{PUSH}", params={"format": "json"})
    assert r.status_code == 200, r.text

    r = s.post(
        f"{base}{PUSH}",
        params={"format": "json"},
        data={"pushTokenHash": "abc", "devicePublicKey": pem, "proxyServer": PROXY},
    )
    assert r.status_code == 400
    assert r.json()["ocs"]["data"] == {"message": "INVALID_PUSHTOKEN_HASH"}
    r = _register(s, base, pem, proxy="http://example.org/")
    assert r.status_code == 400
    assert r.json()["ocs"]["data"] == {"message": "INVALID_PROXY_SERVER"}


class _Proxy(BaseHTTPRequestHandler):
    received: list = []
    unknown: list = []

    def do_POST(self):  # noqa: N802 (http.server's name)
        body = self.rfile.read(int(self.headers.get("Content-Length", 0))).decode()
        form = parse_qs(body)
        entries = [json.loads(v[0]) for k, v in sorted(form.items()) if k.startswith("notifications[")]
        _Proxy.received.append((self.path, entries))
        answer = json.dumps({"success": len(entries), "failed": 0, "unknown": _Proxy.unknown}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(answer)))
        self.end_headers()
        self.wfile.write(answer)

    def log_message(self, *args):
        pass


def _wait(pred, what):
    for _ in range(60):
        got = pred()
        if got:
            return got
        time.sleep(0.5)
    raise AssertionError(f"no {what}: {_Proxy.received!r}")


def test_delivery_through_the_proxy(target):
    if target.get("target") != "enoiko":
        pytest.skip("the reference takes https proxies only; the hand-over is pinned on Enoiko")
    from test_share_mounts import _share

    base = target["base_url"]
    bob, alice = _session(target, "bob"), _session(target, "Alice")
    server = HTTPServer(("127.0.0.1", 0), _Proxy)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    _Proxy.received, _Proxy.unknown = [], []
    proxy = f"http://127.0.0.1:{server.server_port}/"
    key, pem = _device()
    try:
        bob.delete(f"{base}{NOTIFS}", params={"format": "json"})
        r = _register(bob, base, pem, proxy=proxy)
        assert r.status_code == 201, r.text
        reg = r.json()["ocs"]["data"]

        d = f"push-{uuid.uuid4().hex[:8]}"
        alice_uid = target["users"]["Alice"]["login"]
        assert alice.request("MKCOL", f"{base}/remote.php/dav/files/{alice_uid}/{d}").status_code == 201
        _share(target, "Alice", "bob", d)

        path, (entry,) = _wait(lambda: _Proxy.received and _Proxy.received[0], "push")
        assert path == "/notifications"
        assert entry["deviceIdentifier"] == reg["deviceIdentifier"]
        assert entry["priority"] == "normal" and entry["type"] == "alert"
        cipher = base64.b64decode(entry["subject"])
        _verify(reg["publicKey"], entry["signature"], data=cipher)
        clear = json.loads(key.decrypt(cipher, OAEP))
        assert clear["app"] == "files_sharing" and clear["type"] == "local_share"
        assert d in clear["subject"]
        listed = bob.get(f"{base}{NOTIFS}", params={"format": "json"}).json()["ocs"]["data"]
        assert clear["nid"] in [n["notification_id"] for n in listed]

        # Dismissed on one phone: withdrawn from the others.
        _Proxy.unknown = [reg["deviceIdentifier"]]
        assert bob.delete(f"{base}{NOTIFS}/{clear['nid']}", params={"format": "json"}).status_code == 200
        _, (gone,) = _wait(lambda: len(_Proxy.received) > 1 and _Proxy.received[1], "withdrawal")
        assert gone["type"] == "background"
        assert json.loads(key.decrypt(base64.b64decode(gone["subject"]), OAEP)) == {
            "nid": clear["nid"],
            "delete": True,
        }
        # The proxy said it no longer knows the device: it is gone.
        time.sleep(1)
        assert bob.delete(f"{base}{PUSH}", params={"format": "json"}).status_code == 200
        alice.request("DELETE", f"{base}/remote.php/dav/files/{alice_uid}/{d}")
    finally:
        bob.delete(f"{base}{PUSH}", params={"format": "json"})
        server.shutdown()
