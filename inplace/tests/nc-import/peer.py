"""Another Nextcloud for the tests of federated sharing: publishes its key,
notes what it is told, signs what it says, and shares one file.

What it does was measured on the 35.0.4 reference (decision
`nc-federation.md`). Standard library only.
"""

from __future__ import annotations

import base64
import email.utils
import hashlib
import json
import threading
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlsplit

from idp import E, prime

SIGNED = "(request-target) content-length date digest host"
FILE = b"from the other server\n"


def der(tag: int, *parts: bytes) -> bytes:
    body = b"".join(parts)
    n = len(body)
    size = bytes([n]) if n < 128 else (lambda b: bytes([128 + len(b)]) + b)(n.to_bytes((n.bit_length() + 7) // 8, "big"))
    return bytes([tag]) + size + body


def integer(n: int) -> bytes:
    return der(2, n.to_bytes(n.bit_length() // 8 + 1, "big"))


class Peer:
    def __init__(self, url: str):
        self.url = url
        self.told: list[dict] = []
        self.secrets: set[str] = set()  # of the shares it made
        p, q = prime(1024), prime(1024)
        self._n, self._d = p * q, pow(E, -1, (p - 1) * (q - 1))
        rsa = der(0x30, bytes.fromhex("06092a864886f70d0101010500"))
        info = der(0x30, rsa, der(3, b"\0", der(0x30, integer(self._n), integer(E))))
        text = base64.b64encode(info).decode()
        lines = [text[i:i + 64] for i in range(0, len(text), 64)]
        self.pem = "\n".join(["-----BEGIN PUBLIC KEY-----", *lines, "-----END PUBLIC KEY-----", ""])
        peer = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass

            def answer(self, status: int, body: bytes, kind="application/json"):
                self.send_response(status)
                self.send_header("Content-Type", kind)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def visitor(self) -> bool:
                user = base64.b64decode(self.headers.get("Authorization", "").removeprefix("Basic "))
                return user.decode().partition(":")[0] in peer.secrets

            def do_GET(self):
                if self.path.startswith("/.well-known/ocm"):
                    self.answer(200, json.dumps(peer.discovery()).encode())
                elif self.path == "/public.php/webdav/hello.txt" and self.visitor():
                    self.answer(200, FILE, "text/plain")
                else:
                    self.answer(404, b"")

            def do_PROPFIND(self):
                self.rfile.read(int(self.headers.get("Content-Length") or 0))
                if not self.visitor():
                    self.answer(401, b"")
                    return
                root = self.path.rstrip("/") == "/public.php/webdav"
                show = [root] + ([False] if root and self.headers.get("Depth") != "0" else [])
                self.answer(207, peer.listing(show), "application/xml")

            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                if self.path == "/ocm/notifications" and "Signature" in self.headers:
                    peer.told.append(body)
                    if body["notificationType"] == "REQUEST_RESHARE":
                        self.answer(201, b'{"token": "anewtoken", "providerId": "99"}')
                        return
                self.answer(201, b"[]")

        at = urlsplit(url)
        self._server = ThreadingHTTPServer((at.hostname, at.port), Handler)
        threading.Thread(target=self._server.serve_forever, daemon=True).start()

    def discovery(self) -> dict:
        return {"enabled": True, "apiVersion": "1.0-proposal1", "version": "1.1.2",
                "endPoint": f"{self.url}/ocm",
                "publicKey": {"keyId": f"{self.url}/ocm#signature", "publicKeyPem": self.pem},
                "resourceTypes": [{"name": "file", "shareTypes": ["user"],
                                   "protocols": {"webdav": "/public.php/webdav/"}}]}

    @staticmethod
    def listing(folders: list[bool]) -> bytes:
        out = ""
        for is_folder in folders:
            what = ("<d:resourcetype><d:collection/></d:resourcetype><oc:permissions>RGDNVCK</oc:permissions>"
                    if is_folder else f"<d:resourcetype/><d:getcontentlength>{len(FILE)}</d:getcontentlength>"
                    "<d:getcontenttype>text/plain</d:getcontenttype><oc:permissions>RGDNVW</oc:permissions>")
            out += (f"<d:response><d:href>/public.php/webdav/{'' if is_folder else 'hello.txt'}</d:href>"
                    f"<d:propstat><d:prop>{what}<d:getetag>&quot;e{int(is_folder)}&quot;</d:getetag>"
                    "<d:getlastmodified>Tue, 14 Nov 2023 22:13:20 GMT</d:getlastmodified></d:prop>"
                    "<d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>")
        return ('<?xml version="1.0"?><d:multistatus xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">'
                f"{out}</d:multistatus>").encode()

    def tell(self, base: str, kind: str, share: str, secret: str, **more: str) -> int:
        """Send `base` a signed notification about a share; its answer's status."""
        body = json.dumps({"notificationType": kind, "resourceType": "file", "providerId": share,
                           "notification": {"sharedSecret": secret, "message": kind, **more}}).encode()
        digest = "SHA-512=" + base64.b64encode(hashlib.sha512(body).digest()).decode()
        date = email.utils.formatdate(usegmt=True)
        text = (f"(request-target): post /ocm/notifications\ncontent-length: {len(body)}\ndate: {date}\n"
                f"digest: {digest}\nhost: {urlsplit(base).netloc}")
        # EMSA-PKCS1-v1_5 with SHA-512 (RFC 8017, 9.2)
        hashed = bytes.fromhex("3051300d060960864801650304020305000440") + hashlib.sha512(text.encode()).digest()
        block = b"\0\1" + b"\xff" * (256 - 3 - len(hashed)) + b"\0" + hashed
        signature = base64.b64encode(pow(int.from_bytes(block, "big"), self._d, self._n).to_bytes(256, "big")).decode()
        req = urllib.request.Request(f"{base}/ocm/notifications", data=body, method="POST", headers={
            "Content-Type": "application/json", "Date": date, "Digest": digest,
            "Signature": f'keyId="{self.url}/ocm#signature",algorithm="rsa-sha512",headers="{SIGNED}",'
                         f'signature="{signature}"'})
        try:
            with urllib.request.urlopen(req, timeout=30) as r:
                return r.status
        except urllib.error.HTTPError as e:
            return e.code

    def stop(self):
        self._server.shutdown()
        self._server.server_close()
