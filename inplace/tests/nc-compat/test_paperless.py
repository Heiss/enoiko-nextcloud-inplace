"""Send a file to Paperless-ngx, Nextcloud's ``integration_paperless`` app
(decision ``nc-paperless.md``).

Regression it would catch: upstream Enoiko has no such endpoint, so the
app's "Send to Paperless" was gone after the move. Pinned on both targets
against a fake Paperless on this machine: the config call, the refusals
(500 with ``data: null``) for an unconfigured account, an unknown file and
a folder, and what reaches Paperless (path, ``Token`` header, the two
multipart parts). The reference reaches the fake only while
``allow_local_remote_servers`` is set, which the test sets and removes.
"""

from __future__ import annotations

import http.server
import os
import re
import subprocess
import threading
import uuid

import pytest
import requests

OCS = {"OCS-APIRequest": "true"}
APP = "/ocs/v2.php/apps/integration_paperless"
J = {"format": "json"}


class _Paperless(http.server.BaseHTTPRequestHandler):
    seen: list = []

    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("content-length") or 0)) if \
            self.headers.get("content-length") else self._chunked()
        _Paperless.seen.append((self.path, {k.lower(): v for k, v in self.headers.items()}, body))
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(b'"5c0ffee0-task"')

    def _chunked(self):
        out = b""
        while True:
            size = int(self.rfile.readline().strip(), 16)
            if size == 0:
                self.rfile.readline()
                return out
            out += self.rfile.read(size)
            self.rfile.readline()

    def log_message(self, *a):
        pass


@pytest.fixture
def paperless(target):
    srv = http.server.ThreadingHTTPServer(("0.0.0.0", 0), _Paperless)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    _Paperless.seen = []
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
    yield f"http://{host}:{srv.server_address[1]}"
    srv.shutdown()
    if nc:
        subprocess.run([*occ, "config:system:delete", "allow_local_remote_servers"],
                       capture_output=True)


def _session(target, uid="bob"):
    cred = target["users"][uid]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    s.headers.update(OCS)
    return s


def _fileid(r):
    return int(re.match(r"0*(\d+)", r.headers["OC-FileId"]).group(1))


def test_send_to_paperless(target, paperless):
    base, uid = target["base_url"], target["users"]["Alice"]["login"]
    s = _session(target, "Alice")
    files = f"{base}/remote.php/dav/files/{uid}"
    tag = uuid.uuid4().hex[:8]
    name, folder = f"scan-{tag}.pdf", f"pl-{tag}"
    r = s.put(f"{files}/{name}", data=b"%PDF-1.4 hello", headers={"Content-Type": "application/pdf"})
    assert r.status_code == 201, r.text
    fid = _fileid(r)
    r = s.request("MKCOL", f"{files}/{folder}")
    assert r.status_code == 201
    r = s.request("PROPFIND", f"{files}/{folder}", headers={"Depth": "0"},
                  data='<d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">'
                       '<d:prop><oc:fileid/></d:prop></d:propfind>')
    did = int(re.search(r"fileid>(\d+)<", r.text).group(1))
    try:
        failed = {"ocs": {"meta": {"status": "failure", "statuscode": 500, "message": ""},
                          "data": None}}
        s.put(f"{base}{APP}/config", params=J, json={"url": "", "token": ""})
        r = s.post(f"{base}{APP}/upload/{fid}", params=J)
        assert (r.status_code, r.json()) == (500, failed)

        r = s.put(f"{base}{APP}/config", params=J, json={"url": paperless})
        assert r.status_code == 400 and r.text == ""
        r = s.put(f"{base}{APP}/config", params=J, json={"url": paperless, "token": "tok-123"})
        assert r.status_code == 200 and r.json()["ocs"]["data"] is None, r.text

        for bad in (999999999, did):
            r = s.post(f"{base}{APP}/upload/{bad}", params=J)
            assert (r.status_code, r.json()) == (500, failed), bad
        assert _Paperless.seen == []

        r = s.post(f"{base}{APP}/upload/{fid}", params=J)
        assert r.status_code == 200 and r.json()["ocs"]["data"] is None, r.text
        assert len(_Paperless.seen) == 1
        path, headers, body = _Paperless.seen[0]
        assert path == "/api/documents/post_document/"
        assert headers["authorization"] == "Token tok-123"
        assert headers["content-type"].startswith("multipart/form-data; boundary=")
        assert re.search(rb'Content-Disposition: form-data; name="document"; filename="'
                         + name.encode() + rb'"', body)
        assert b"Content-Type: application/pdf" in body and b"%PDF-1.4 hello" in body
        assert re.search(rb'name="title"\r\n(Content-Length: \d+\r\n)?\r\n' + name.encode(), body)
    finally:
        s.put(f"{base}{APP}/config", params=J, json={"url": "", "token": ""})
        s.delete(f"{files}/{name}")
        s.delete(f"{files}/{folder}")
