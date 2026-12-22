"""An OpenID Connect provider for the tests: signs in whoever `login` says,
without asking. Standard library only; its key is made at every start.

Like the ones people run it has one issuer per application, with a slash at
the end, and says nothing about `email_verified` unless told to.
"""

from __future__ import annotations

import base64
import hashlib
import http.cookiejar
import json
import secrets
import threading
import time
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlencode, urlsplit

E = 65537


def b64(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode()


def number(n: int) -> str:
    return b64(n.to_bytes((n.bit_length() + 7) // 8, "big"))


def prime(bits: int) -> int:
    while True:
        p = secrets.randbits(bits) | (3 << (bits - 2)) | 1
        if p % E != 1 and all(p % q for q in (3, 5, 7, 11, 13, 17, 19, 23)) \
                and all(pow(a, p - 1, p) == 1 for a in (2, 3, 5, 7)):
            return p


class Idp:
    def __init__(self, host: str, port: int, app: str = "nextcloud"):
        self.host, self.port = host, port
        self.issuer = f"http://{host}:{port}/application/o/{app}/"
        self.claims: dict = {}
        self.redirect_uris: list[str] = []  # as asked for, newest last
        self._codes: dict[str, dict] = {}
        p, q = prime(1024), prime(1024)
        self._n, self._d = p * q, pow(E, -1, (p - 1) * (q - 1))
        idp = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass

            def answer(self, body: dict):
                data = json.dumps(body).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            def do_GET(self):
                url = urlsplit(self.path)
                query = {k: v[0] for k, v in parse_qs(url.query).items()}
                what = url.path.rstrip("/").rpartition("/")[2]
                if what == "openid-configuration":
                    self.answer(idp.discovery())
                elif what == "jwks":
                    self.answer({"keys": [{"kty": "RSA", "use": "sig", "alg": "RS256", "kid": "k",
                                           "n": number(idp._n), "e": number(E)}]})
                elif what == "authorize":
                    idp.redirect_uris.append(query["redirect_uri"])
                    code = secrets.token_urlsafe(16)
                    idp._codes[code] = {**idp.claims, "nonce": query.get("nonce"),
                                        "aud": query["client_id"]}
                    self.send_response(302)
                    self.send_header("Location", query["redirect_uri"] + "?" + urlencode(
                        {"code": code, "state": query["state"]}))
                    self.end_headers()
                elif what == "userinfo":
                    self.answer(idp.claims)
                else:
                    self.send_error(404)

            def do_POST(self):
                form = parse_qs(self.rfile.read(int(self.headers["Content-Length"])).decode())
                claims = idp._codes.pop(form.get("code", [""])[0], None)
                if claims is None:
                    self.send_error(400)
                    return
                self.answer({"access_token": secrets.token_urlsafe(16), "token_type": "Bearer",
                             "expires_in": 300, "id_token": idp.token(claims)})

        self._server = ThreadingHTTPServer(("0.0.0.0", port), Handler)
        threading.Thread(target=self._server.serve_forever, daemon=True).start()

    def login(self, sub: str, name: str, email: str | None, **claims):
        """Whom it signs in from now on."""
        self.claims = {"sub": sub, "preferred_username": name, "name": name, **claims}
        if email:
            self.claims["email"] = email

    def discovery(self) -> dict:
        at = f"http://{self.host}:{self.port}/application/o"
        return {"issuer": self.issuer, "authorization_endpoint": f"{at}/authorize/",
                "token_endpoint": f"{at}/token/", "userinfo_endpoint": f"{at}/userinfo/",
                "jwks_uri": f"{self.issuer}jwks/", "response_types_supported": ["code"],
                "subject_types_supported": ["public"],
                "id_token_signing_alg_values_supported": ["RS256"]}

    def token(self, claims: dict) -> str:
        now = int(time.time())
        body = {"iss": self.issuer, "iat": now, "exp": now + 300, "sid": secrets.token_hex(8), **claims}
        text = ".".join(b64(json.dumps(p).encode())
                        for p in ({"alg": "RS256", "kid": "k", "typ": "JWT"}, body))
        # EMSA-PKCS1-v1_5 with SHA-256 (RFC 8017, 9.2)
        digest = bytes.fromhex("3031300d060960864801650304020105000420") + hashlib.sha256(text.encode()).digest()
        block = b"\0\1" + b"\xff" * (256 - 3 - len(digest)) + b"\0" + digest
        return f"{text}.{b64(pow(int.from_bytes(block, 'big'), self._d, self._n).to_bytes(256, 'big'))}"

    def stop(self):
        self._server.shutdown()
        self._server.server_close()


def browse(url: str) -> tuple[str, str]:
    """Follow a sign-in like a browser: the address it ends at, and the page.

    That can be an error page: Enoiko's own pages are 404 where the frontend
    is not built, as in CI.
    """
    opener = urllib.request.build_opener(
        urllib.request.HTTPCookieProcessor(http.cookiejar.CookieJar()))
    try:
        answer = opener.open(url, timeout=30)
    except urllib.error.HTTPError as e:
        answer = e
    with answer:
        return answer.url, answer.read().decode(errors="replace")
