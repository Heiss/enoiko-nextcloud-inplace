"""Text files open in the server's editor from the apps, as with Nextcloud's Text.

The Android and iOS apps offer "edit" on a text file only when the
``files.directEditing`` capability is there, then ask
``directEditing/open`` for a link and load it in a web view. Regression
it would catch: no capability and 404 on the API, so the apps could only
download the file (decision ``nc-direct-editing.md``). The API runs
against the reference too; the editing session is Enoiko's own.
"""

from __future__ import annotations

import re
import uuid
from urllib.parse import urlsplit

import requests

OCS = {"OCS-APIRequest": "true"}
API = "/ocs/v2.php/apps/files/api/v1/directEditing"


def _session(target, uid):
    cred = target["users"][uid]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    s.headers.update(OCS)
    s.params = {"format": "json"}
    return s


def _dav(target, uid, name):
    login = target["users"][uid]["login"]
    return f"{target['base_url']}/remote.php/dav/files/{login}/{name}"


def _local(target, url):
    """The link's path on the target (the server's own base URL may name
    the host differently from the suite)."""
    path = urlsplit(url).path
    assert re.fullmatch(r"/apps/files/directEditing/[A-Za-z0-9]{64}", path), url
    return target["base_url"].rstrip("/") + path


def test_editors_open_and_create(target):
    base = target["base_url"]
    s = _session(target, "Alice")
    login = target["users"]["Alice"]["login"]
    caps = s.get(f"{base}/ocs/v2.php/cloud/capabilities").json()["ocs"]["data"]["capabilities"]
    de = caps["files"]["directEditing"]
    assert de["url"].endswith(API) and de["supportsFileId"] is True and de["etag"]

    d = s.get(f"{base}{API}").json()["ocs"]["data"]
    assert "text/markdown" in d["editors"]["text"]["mimetypes"]
    assert d["creators"]["textdocument"]["editor"] == "text"
    assert d["creators"]["textdocument"]["extension"] == "md"
    t = s.get(f"{base}{API}/templates/text/textdocument").json()["ocs"]["data"]
    assert t["templates"]["empty"]["mimetype"] == "text/markdown"

    name = f"de-{uuid.uuid4().hex[:8]}.md"
    plain = requests.Session()
    plain.auth = s.auth
    assert plain.put(_dav(target, "Alice", name), data=b"# hi\n").status_code in (201, 204)
    try:
        r = s.post(f"{base}{API}/open", data={"path": f"/{name}", "editorId": "text"})
        assert r.status_code == 200, r.text
        url = _local(target, r.json()["ocs"]["data"]["url"])
        # The link opens the editor once.
        assert requests.get(url).status_code == 200
        assert requests.get(url).status_code == 404

        r = s.post(f"{base}{API}/open", data={"path": "/de-missing.md"})
        assert r.status_code == 403
        assert r.json()["ocs"]["data"] == {"message": f"Failed to open file: /{login}/files/de-missing.md"}

        new = f"de-{uuid.uuid4().hex[:8]}.md"
        r = s.post(f"{base}{API}/create", data={"path": f"/{new}", "editorId": "text", "creatorId": "textdocument"})
        assert r.status_code == 200, r.text
        _local(target, r.json()["ocs"]["data"]["url"])
        assert plain.get(_dav(target, "Alice", new)).status_code == 200
        r = s.post(f"{base}{API}/create", data={"path": f"/{new}", "editorId": "text", "creatorId": "textdocument"})
        assert r.status_code == 403
        assert r.json()["ocs"]["data"] == {"message": "Failed to create file: File already exists"}
        plain.delete(_dav(target, "Alice", new))
    finally:
        plain.delete(_dav(target, "Alice", name))


def test_editing_session(target):
    if target.get("target") != "enoiko":
        import pytest

        pytest.skip("Nextcloud's Text editor speaks its own session API; Enoiko's page is pinned here")
    base = target["base_url"]
    s = _session(target, "Alice")
    plain = requests.Session()
    plain.auth = s.auth
    name = f"de-{uuid.uuid4().hex[:8]}.md"
    dav = _dav(target, "Alice", name)
    plain.put(dav, data=b"# first\n")
    try:
        url = _local(target, s.post(f"{base}{API}/open", data={"path": f"/{name}"}).json()["ocs"]["data"]["url"])
        page = requests.get(url)
        assert "DirectEditingMobileInterface" in page.text
        assert "script-src 'nonce-" in page.headers["Content-Security-Policy"]
        key = re.search(r'data-session="([A-Za-z0-9]+)"', page.text).group(1)
        content = f"{base}/apps/files/directEditing/session/content"
        h = {"X-Direct-Editing-Session": key}

        r = requests.get(content, headers=h)
        assert r.status_code == 200 and r.text == "# first\n"
        etag = r.headers["ETag"]

        # Without the starting version, or with a stale one, nothing is written.
        assert requests.put(content, headers=h, data=b"x").status_code == 428
        r = requests.put(content, headers={**h, "If-Match": etag}, data="# second\n".encode())
        assert r.status_code == 204, r.text
        assert plain.get(dav).text == "# second\n"
        assert requests.put(content, headers={**h, "If-Match": etag}, data=b"lost").status_code == 412
        assert plain.get(dav).text == "# second\n"

        # The key reaches nothing without the header, and a made-up key nothing at all.
        assert requests.get(content).status_code == 404
        assert requests.get(content, headers={"X-Direct-Editing-Session": "x" * 64}).status_code == 404

        # It ends with the account.
        a = target["users"]["admin"]
        alice = f"{base}/ocs/v2.php/cloud/users/{target['users']['Alice']['login']}"
        def switch(to):
            r = requests.put(f"{alice}/{to}", auth=(a["login"], a["password"]),
                             params={"format": "json"}, headers={"OCS-APIRequest": "true"})
            assert r.status_code == 200, r.text
        switch("disable")
        try:
            assert requests.get(content, headers=h).status_code == 404
        finally:
            switch("enable")
        assert requests.get(content, headers=h).status_code == 200
    finally:
        plain.delete(dav)
