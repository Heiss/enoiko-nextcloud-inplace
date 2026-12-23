"""Federated sharing, step 2: shares another server makes with an account
here (decision ``nc-federation.md``).

A stand-in peer on this machine publishes OCM discovery with its own key
and signs its requests as Nextcloud does (draft-cavage, ``rsa-sha512``).
Pinned on both targets: a signed share becomes a pending remote share,
accepting it tells the sender ``SHARE_ACCEPTED`` signed by the target's
published key, the sender's ``SHARE_UNSHARED`` removes it, declining tells
``SHARE_DECLINED``; and the refusals for an unsigned request, an unknown
recipient and a cloud id on another host than the signer's.

The accepted share is mounted (step 2b): the stand-in serves its
``/public.php/webdav`` by passing it on to a public link on the target
itself, and the mount answers with the properties the reference gives a
remote mount, reads, writes and moves through to the sender, and leaving
it by deleting the mount point tells the sender ``SHARE_DECLINED``.

The reference allows five federation requests per address in twenty
minutes (``FederationRateLimit``); the fixture empties its counter. It
reaches the stand-in only while ``allow_local_remote_servers`` is set,
which the fixture sets and removes.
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
    # The stand-in serves its /public.php/webdav (and the status.php and
    # shareinfo a recipient asks first) by passing them on to the target's
    # own, so a share it makes can be a link on the target.
    target_base = ""
    dav: list = []

    def _proxy(self):
        body = self.rfile.read(int(self.headers.get("content-length") or 0))
        headers = {k: v for k, v in self.headers.items()
                   if k.lower() not in ("host", "content-length", "connection")}
        if "Destination" in headers:
            headers["Destination"] = headers["Destination"].replace(_Peer.url, _Peer.target_base)
        r = requests.request(self.command, _Peer.target_base + self.path, data=body,
                             headers=headers, allow_redirects=False)
        _Peer.dav.append((self.command, self.path))
        out = r.content.replace(_Peer.target_base.encode(), _Peer.url.encode())
        self.send_response(r.status_code)
        for k, v in r.headers.items():
            if k.lower() not in ("content-length", "transfer-encoding", "connection",
                                 "content-encoding"):
                self.send_header(k, v)
        self.send_header("Content-Length", str(len(out)))
        self.end_headers()
        self.wfile.write(out)

    def do_PROPFIND(self):
        self._proxy()

    def do_PUT(self):
        self._proxy()

    def do_MKCOL(self):
        self._proxy()

    def do_MOVE(self):
        self._proxy()

    def do_DELETE(self):
        self._proxy()

    def do_PROPPATCH(self):
        self._proxy()

    def do_GET(self):
        if self.path.startswith(("/public.php/", "/status.php")):
            return self._proxy()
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
        if not self.path.startswith("/ocm/"):
            return self._proxy()  # shareinfo, which the reference asks before mounting
        body = self.rfile.read(int(self.headers.get("content-length") or 0))
        _Peer.seen.append((self.path, {k.lower(): v for k, v in self.headers.items()}, body))
        # A share offered to the stand-in is taken, as a Nextcloud takes it;
        # asked to reshare, it answers as an owner's server does.
        out = b"[]"
        if self.path.endswith("/shares"):
            out = b'{"recipientDisplayName":"Remote Bob","recipientUserId":"remotebob"}'
        elif json.loads(body or b"{}").get("notificationType") == "REQUEST_RESHARE":
            sender = json.loads(body)["notification"]["senderId"]
            out = json.dumps({"token": f"tok-{sender}"[:32],
                              "providerId": f"p-{sender}"}).encode()
        self.send_response(201)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(out)))
        self.end_headers()
        self.wfile.write(out)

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
        # Each test sends a few federation requests; the reference allows
        # five per address in twenty minutes, so its counter starts empty.
        subprocess.run(["docker", "exec", container, "php", "-r",
                        '(new PDO("sqlite:/var/www/html/data/nextcloud.db"))'
                        '->exec("DELETE FROM oc_ratelimit_entries");'],
                       check=True, capture_output=True)
        host = subprocess.run(["docker", "inspect", "-f",
                               "{{range .NetworkSettings.Networks}}{{.Gateway}}{{end}}", container],
                              check=True, capture_output=True, text=True).stdout.strip()
    else:
        host = "127.0.0.1"
    _Peer.url = f"http://{host}:{srv.server_address[1]}"
    _Peer.pem = key.public_key().public_bytes(
        serialization.Encoding.PEM, serialization.PublicFormat.SubjectPublicKeyInfo).decode()
    _Peer.seen = []
    _Peer.dav = []
    _Peer.target_base = target["base_url"].rstrip("/")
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


PROPS = ('<?xml version="1.0"?><d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns" '
         'xmlns:nc="http://nextcloud.org/ns" '
         'xmlns:ocs="http://open-collaboration-services.org/ns"><d:prop>'
         '<d:getetag/><d:resourcetype/><d:getcontentlength/><oc:fileid/><oc:permissions/>'
         '<ocs:share-permissions/><oc:owner-id/><nc:mount-type/><nc:is-mount-root/>'
         '<oc:size/></d:prop></d:propfind>')


def _entries(r):
    out = {}
    for block in re.findall(r"<d:response>.*?</d:response>", r.text, re.S):
        href = urllib.parse.unquote(re.search(r"<d:href>([^<]*)</d:href>", block).group(1))
        ok = block.split("HTTP/1.1 200 OK")[0]
        props = dict(re.findall(r"<\w+:([\w-]+)(?: [^>]*)?>([^<]*)</", ok))
        props["collection"] = "<d:collection/>" in ok
        out[href] = props
    return out


def test_accepted_share_is_mounted_from_the_sender(target, peer):
    """Pinned on Enoiko; the reference's answers are the measurement in
    ``nc-federation.md``. In this sandbox the reference builds the WebDAV
    address of an http sender wrongly (its log shows
    ``http://localhosthttp://<peer>/public.php/webdav/``), lists the mount
    and then answers 404 inside it."""
    if target.get("target") != "enoiko":
        return
    s, uid = _alice(target)
    base = target["base_url"]
    tag = uuid.uuid4().hex[:8]
    bob = requests.Session()
    bob.auth = (target["users"]["bob"]["login"], target["users"]["bob"]["app_password"])
    src = f"fed-src-{tag}"
    bdav = f"{base}/remote.php/dav/files/bob/{src}"
    assert bob.request("MKCOL", bdav).status_code == 201
    assert bob.put(f"{bdav}/hello.txt", data=b"hello from bob").status_code == 201
    r = bob.post(f"{base}/ocs/v2.php/apps/files_sharing/api/v1/shares?format=json",
                 headers={"OCS-APIRequest": "true"},
                 data={"path": f"/{src}", "shareType": 3, "permissions": 15})
    assert r.status_code == 200, r.text
    token = r.json()["ocs"]["data"]["token"]

    pid, name = f"m{tag}", f"fed-m-{tag}"
    r = _send(target, peer, "/ocm/shares", _share(target, uid, name, pid, token),
              address=f"198.51.100.{int(tag[:2], 16)}")
    assert r.status_code == 201, r.text
    [row] = _pending(s, base, name)
    assert s.post(f"{base}{RS}/pending/{row['id']}", params={"format": "json"}).status_code == 200

    dav = f"{base}/remote.php/dav/files/{uid}"
    owner = "Carol@" + urllib.parse.urlsplit(_Peer.url).netloc
    try:
        # In the listing of the folder that holds it.
        root = _entries(s.request("PROPFIND", dav + "/", data=PROPS, headers={"Depth": "1"}))
        m = root[f"/remote.php/dav/files/{uid}/{name}/"]
        assert m["collection"] and m["mount-type"] == "shared" and m["is-mount-root"] == "true"
        assert (m["permissions"], m["share-permissions"], m["owner-id"]) == (
            "SRGDNVCK", "31", owner)

        # Inside it.
        r = s.request("PROPFIND", f"{dav}/{name}", data=PROPS, headers={"Depth": "1"})
        assert r.status_code == 207, r.text
        inside = _entries(r)
        f = inside[f"/remote.php/dav/files/{uid}/{name}/hello.txt"]
        assert (f["permissions"], f["share-permissions"], f["is-mount-root"]) == (
            "SRGDNVW", "19", "false")
        assert f["getcontentlength"] == "14" and f["mount-type"] == "shared"
        assert f["owner-id"] == owner
        assert s.get(f"{dav}/{name}/hello.txt").content == b"hello from bob"
        # The row's file facts are filled once the mount has been read
        # (the reference on first use, Enoiko when accepting).
        [mine] = [x for x in s.get(f"{base}{RS}", params={"format": "json"}).json()["ocs"]["data"]
                  if x["remote_id"] == pid]
        assert int(m["fileid"]) == mine["file_id"]
        assert (mine["type"], mine["mimetype"], mine["permissions"], mine["item_size"]) == (
            "dir", "httpd/unix-directory", 31, -1)

        # Writes go through to the sender.
        assert s.put(f"{dav}/{name}/new.txt", data=b"from alice").status_code == 201
        assert bob.get(f"{bdav}/new.txt").content == b"from alice"
        assert s.request("MKCOL", f"{dav}/{name}/sub").status_code == 201
        r = s.request("MOVE", f"{dav}/{name}/new.txt",
                      headers={"Destination": f"{dav}/{name}/sub/new.txt"})
        assert r.status_code == 201, r.text
        assert bob.get(f"{bdav}/sub/new.txt").content == b"from alice"
        out = f"fed-out-{tag}.txt"
        r = s.request("MOVE", f"{dav}/{name}/sub/new.txt", headers={"Destination": f"{dav}/{out}"})
        assert r.status_code == 201, r.text
        assert s.get(f"{dav}/{out}").content == b"from alice"
        assert bob.get(f"{bdav}/sub/new.txt").status_code == 404
        assert s.delete(f"{dav}/{out}").status_code == 204
        # Folders move across the edge with everything in them, both ways
        # (step 4); the source goes only once all of it has arrived.
        assert s.put(f"{dav}/{name}/sub/deep.txt", data=b"deep").status_code == 201
        assert s.request("MKCOL", f"{dav}/{name}/sub/inner").status_code == 201
        assert s.put(f"{dav}/{name}/sub/inner/x.txt", data=b"x").status_code == 201
        here = f"fed-dir-{tag}"
        r = s.request("MOVE", f"{dav}/{name}/sub", headers={"Destination": f"{dav}/{here}"})
        assert r.status_code == 201, r.text
        assert s.get(f"{dav}/{here}/inner/x.txt").content == b"x"
        assert s.get(f"{dav}/{here}/deep.txt").content == b"deep"
        assert bob.request("PROPFIND", f"{bdav}/sub", headers={"Depth": "0"}).status_code == 404
        r = s.request("MOVE", f"{dav}/{here}", headers={"Destination": f"{dav}/{name}/sub"})
        assert r.status_code == 201, r.text
        assert bob.get(f"{bdav}/sub/inner/x.txt").content == b"x"
        assert s.request("PROPFIND", f"{dav}/{here}", headers={"Depth": "0"}).status_code == 404
        assert s.delete(f"{dav}/{name}/sub").status_code == 204
        assert bob.request("PROPFIND", f"{bdav}/sub", headers={"Depth": "0"}).status_code == 404
        assert ("GET", "/public.php/webdav/hello.txt") in _Peer.dav

        # A lock inside the mount is this server's, as between two
        # Nextclouds: it holds against the recipient's writes without its
        # token, not against the sender (step 4).
        lockinfo = ('<?xml version="1.0"?><d:lockinfo xmlns:d="DAV:"><d:lockscope><d:exclusive/>'
                    '</d:lockscope><d:locktype><d:write/></d:locktype><d:owner>x</d:owner>'
                    '</d:lockinfo>')
        r = s.request("LOCK", f"{dav}/{name}/hello.txt", data=lockinfo,
                      headers={"Timeout": "Second-600", "Content-Type": "application/xml"})
        assert r.status_code == 200, r.text
        lock = r.headers["Lock-Token"].strip("<>")
        assert f"/remote.php/dav/files/{uid}/{name}/hello.txt" in r.text
        assert s.put(f"{dav}/{name}/hello.txt", data=b"x").status_code == 423
        assert bob.put(f"{bdav}/hello.txt", data=b"hello from bob").status_code == 204
        r = s.put(f"{dav}/{name}/hello.txt", data=b"hello from bob",
                  headers={"If": f"(<{lock}>)"})
        assert r.status_code in (201, 204), r.text
        r = s.request("UNLOCK", f"{dav}/{name}/hello.txt", headers={"Lock-Token": f"<{lock}>"})
        assert r.status_code == 204

        # A favorite stays here; the modification time goes to the sender.
        fav = ('<?xml version="1.0"?><d:propertyupdate xmlns:d="DAV:" '
               'xmlns:oc="http://owncloud.org/ns"><d:set><d:prop><oc:favorite>1</oc:favorite>'
               '</d:prop></d:set></d:propertyupdate>')
        r = s.request("PROPPATCH", f"{dav}/{name}/hello.txt", data=fav)
        assert r.status_code == 207 and "HTTP/1.1 200 OK" in r.text, r.text
        ask = ('<?xml version="1.0"?><d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">'
               '<d:prop><oc:favorite/><d:getlastmodified/></d:prop></d:propfind>')
        r = s.request("PROPFIND", f"{dav}/{name}/hello.txt", data=ask, headers={"Depth": "0"})
        assert "<oc:favorite>1</oc:favorite>" in r.text, r.text
        mtime = ('<?xml version="1.0"?><d:propertyupdate xmlns:d="DAV:"><d:set><d:prop>'
                 '<d:lastmodified>1700000000</d:lastmodified></d:prop></d:set></d:propertyupdate>')
        r = s.request("PROPPATCH", f"{dav}/{name}/hello.txt", data=mtime)
        assert r.status_code == 207, r.text
        assert f"/remote.php/dav/files/{uid}/{name}/hello.txt" in r.text
        assert ("PROPPATCH", "/public.php/webdav/hello.txt") in _Peer.dav

        # Deleting the mount point leaves the share.
        assert s.delete(f"{dav}/{name}").status_code == 204
        _told("SHARE_DECLINED", pid, token)
        assert not [x for x in s.get(f"{base}{RS}", params={"format": "json"}).json()["ocs"]["data"]
                    if x["remote_id"] == pid]
        assert bob.get(f"{bdav}/hello.txt").status_code == 200, "the sender's files stay"
    finally:
        for x in s.get(f"{base}{RS}", params={"format": "json"}).json()["ocs"]["data"]:
            if x["remote_id"] == pid:
                s.delete(f"{base}{RS}/{x['id']}", params={"format": "json"})
        bob.delete(bdav)
