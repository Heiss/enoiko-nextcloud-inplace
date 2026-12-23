#!/usr/bin/env python3
"""The door in front of Enoiko that Nextcloud's integration suites go through.

The suites sign in everywhere with an account's login password and set the
server up through Nextcloud's `testing` app. Enoiko takes only app passwords
on the clients' addresses and has no such app. This proxy exchanges a login
password for an app password of the same account, answers for the `testing`
app, gives new accounts the files of `core/skeleton`, and hands on everything else as it came, so that what is measured is the
server.

Standard library only.
"""

from __future__ import annotations

import base64
import http.client
import json
import os
import re
import sys
import threading
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

SCOPES = "enoiko:files:rw,enoiko:calendar:rw,enoiko:contacts:rw,enoiko:sharing:rw"
# The one place where the server itself takes an administrator's password.
PROVISIONING = re.compile(r"(/index\.php)?/ocs/v[12]\.php/cloud/(users|groups)\b")
# Settings of apps by their database keys, and apps switched on and off.
SETTINGS = re.compile(r"(/index\.php)?/ocs/v([12])\.php/(apps/testing/|cloud/apps/)")
TESTING_CONFIG = re.compile(r"(?:/index\.php)?/ocs/v([12])\.php/apps/testing/api/v1/app/([^/?]+/[^/?]+)")
APPS = re.compile(r"/ocs/v[12]\.php/cloud/apps(\?|$)")
# Every request with the start of its answer, in .work/door.log.
LOG = bool(os.environ.get("NC_BEHAT_LOG"))
HOP = {"connection", "keep-alive", "transfer-encoding", "te", "upgrade", "proxy-connection"}

app_passwords: dict[tuple[str, str], str] = {}
lock = threading.Lock()


def fetch(method, path, headers, body=None):
    c = http.client.HTTPConnection("127.0.0.1", SERVER, timeout=60)
    try:
        c.putrequest(method, path, skip_host=True, skip_accept_encoding=True)
        for k, v in headers:
            c.putheader(k, v)
        c.endheaders(body or None)
        r = c.getresponse()
        return r.status, r.reason, r.getheaders(), r.read()
    finally:
        c.close()


def api(path, payload, token=None):
    body = json.dumps(payload).encode()
    headers = [("Host", "localhost"), ("Content-Type", "application/json"),
               ("Content-Length", str(len(body)))]
    if token:
        headers.append(("Authorization", f"Bearer {token}"))
    status, _, _, answer = fetch("POST", path, headers, body)
    return json.loads(answer) if status in (200, 201) else None


def app_password(login, password, fresh=False):
    """None when this is no login password."""
    with lock:
        if fresh or (login, password) not in app_passwords:
            app_passwords.pop((login, password), None)
            session = api("/api/auth/login", {"username": login, "password": password})
            made = session and api("/api/auth/app-passwords", {"label": "behat", "scopes": SCOPES},
                                   session["access_token"])
            if not made:
                return None
            app_passwords[login, password] = made["password"]
        return app_passwords[login, password]


class Door(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_):
        pass

    def body(self):
        if "chunked" in self.headers.get("Transfer-Encoding", "").lower():
            parts = []
            while size := int(self.rfile.readline().split(b";")[0], 16):
                parts.append(self.rfile.read(size))
                self.rfile.readline()
            self.rfile.readline()
            return b"".join(parts)
        return self.rfile.read(int(self.headers.get("Content-Length") or 0))

    def answer(self, status, reason, headers, body):
        if LOG:
            print(self.command, self.path, self.basic(), status, body[:600], file=sys.stderr, flush=True)
        self.send_response_only(status, reason)
        for k, v in headers:
            if k.lower() not in HOP | {"content-length"}:
                self.send_header(k, v)
        length = next((v for k, v in headers if k.lower() == "content-length"), None)
        # HEAD tells the length of what it leaves out.
        if status not in (204, 304):
            self.send_header("Content-Length", length if self.command == "HEAD" and length else str(len(body)))
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)

    def handle_any(self):
        body = self.body()
        if self.path.startswith("/apps/testing/"):
            return self.answer(200, "OK", [], b"")
        if (m := TESTING_CONFIG.match(self.path)) and self.command in ("POST", "DELETE"):
            # A setting by its app and key: Nextcloud's app config, which
            # the server keeps (provisioning_api config, admin password).
            path = f"/ocs/v{m[1]}.php/apps/provisioning_api/api/v1/config/apps/{m[2]}"
            headers = [(k, v) for k, v in self.headers.items()
                       if k.lower() not in HOP | {"content-length", "expect"}]
            headers.append(("Content-Length", str(len(body))))
            return self.answer(*fetch(self.command, path, headers, body))
        if m := SETTINGS.match(self.path):
            if self.command != "GET":
                code = 100 if m[2] == "1" else 200
                return self.answer(200, "OK", [("Content-Type", "application/xml; charset=utf-8")], (
                    f'<?xml version="1.0"?>\n<ocs><meta><status>ok</status><statuscode>{code}</statuscode>'
                    "<message>OK</message></meta><data/></ocs>").encode())
        headers = [(k, v) for k, v in self.headers.items()
                   if k.lower() not in HOP | {"content-length", "expect"}]
        if body or self.command in ("POST", "PUT"):
            headers.append(("Content-Length", str(len(body))))
        who = self.basic()
        if who and not PROVISIONING.match(self.path) and (pw := app_password(*who)):
            result = fetch(self.command, self.path, exchanged(headers, who[0], pw), body)
            # The account was deleted and made again.
            if result[0] == 401 and (pw := app_password(*who, fresh=True)):
                result = fetch(self.command, self.path, exchanged(headers, who[0], pw), body)
        else:
            result = fetch(self.command, self.path, headers, body)
            # Everyone but an administrator needs an app password there too.
            if result[0] == 401 and who and (pw := app_password(*who, fresh=True)):
                result = fetch(self.command, self.path, exchanged(headers, who[0], pw), body)
        if self.command == "POST" and result[0] == 200 and PROVISIONING.fullmatch(self.path):
            new = {k: v[0] for k, v in urllib.parse.parse_qs(body.decode()).items()}
            if "userid" in new and "password" in new:
                furnish(new["userid"], new["password"])
        if self.command == "GET" and APPS.match(self.path):
            # The suites look whether the app is there before they use it.
            status, reason, answered, data = result
            data = (data.replace(b" <apps>\n", b" <apps>\n   <element>testing</element>\n")
                    .replace(b'"apps":[', b'"apps":["testing",'))
            result = status, reason, answered, data
        self.answer(*result)

    def basic(self):
        kind, _, value = self.headers.get("Authorization", "").partition(" ")
        if kind.lower() != "basic":
            return None
        login, _, password = base64.b64decode(value).decode().partition(":")
        return (login, password) if login and password else None

    def __getattr__(self, name):
        # Every method of WebDAV, known to this file or not.
        if name.startswith("do_"):
            return self.handle_any
        raise AttributeError(name)


def furnish(login, password):
    """Give a new account the files that `core/skeleton` has at the moment:
    the suites count on them."""
    pw = app_password(login, password, fresh=True)
    if not pw:
        return
    home = f"/remote.php/dav/files/{urllib.parse.quote(login)}/"
    for item in sorted(SKELETON.rglob("*")):
        data = item.read_bytes() if item.is_file() else b""
        fetch("PUT" if item.is_file() else "MKCOL", home + urllib.parse.quote(str(item.relative_to(SKELETON))),
              exchanged([("Host", "localhost"), ("Content-Length", str(len(data)))], login, pw), data)


def exchanged(headers, login, password):
    value = "Basic " + base64.b64encode(f"{login}:{password}".encode()).decode()
    return [(k, v) for k, v in headers if k.lower() != "authorization"] + [("Authorization", value)]


if __name__ == "__main__":
    PORT, SERVER, SKELETON = int(sys.argv[1]), int(sys.argv[2]), Path(sys.argv[3])
    ThreadingHTTPServer(("127.0.0.1", PORT), Door).serve_forever()
