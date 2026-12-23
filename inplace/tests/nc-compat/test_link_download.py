"""``/s/<token>/download``: what people pass to ``curl``.

Nextcloud 35 answers 303 to the link's public WebDAV address: the file
itself, a folder as a zip, one named file of a folder; a link with a
password is sent to its page, an unknown token is 404. Regression it
would catch: Enoiko sent every download to the link's web page, so a
script got HTML (Nextcloud's Behat sharing suite, "last link share can be
downloaded"). Runs against the reference too.
"""

from __future__ import annotations

import io
import os
import subprocess
import uuid
import zipfile

import pytest
import requests

J = {"format": "json"}
SHARES = "/ocs/v2.php/apps/files_sharing/api/v1/shares"


@pytest.fixture(autouse=True)
def _fresh_rate_limit(target):
    if target.get("target") != "enoiko":
        container = os.environ.get("NC_REF_CONTAINER", "nc-compat-ref")
        subprocess.run(["docker", "exec", container, "php", "-r",
                        '(new PDO("sqlite:/var/www/html/data/nextcloud.db"))'
                        '->exec("DELETE FROM oc_ratelimit_entries");'],
                       check=True, capture_output=True)


def test_download_leads_to_the_content(target):
    base = target["base_url"]
    cred = target["users"]["Alice"]
    alice = requests.Session()
    alice.auth = (cred["login"], cred["app_password"])
    alice.headers.update({"OCS-APIRequest": "true"})
    home = f"{base}/remote.php/dav/files/{cred['login']}"
    name = f"dl-{uuid.uuid4().hex[:8]}"
    assert alice.put(f"{home}/{name}.txt", data=b"hello dl").status_code in (201, 204)
    assert alice.request("MKCOL", f"{home}/{name}").status_code == 201
    assert alice.put(f"{home}/{name}/in.txt", data=b"inner").status_code in (201, 204)

    def link(path, **extra):
        r = alice.post(f"{base}{SHARES}", params=J, data={"path": path, "shareType": 3, **extra})
        assert r.status_code == 200, r.text
        return r.json()["ocs"]["data"]["token"]

    try:
        anon = requests.Session()
        file_token = link(f"/{name}.txt")
        r = anon.get(f"{base}/s/{file_token}/download", allow_redirects=False)
        assert r.status_code == 303
        assert f"/public.php/dav/files/{file_token}" in r.headers["Location"]
        assert anon.get(f"{base}/s/{file_token}/download").content == b"hello dl"
        assert anon.get(f"{base}/index.php/s/{file_token}/download").content == b"hello dl"

        folder_token = link(f"/{name}")
        r = anon.get(f"{base}/s/{folder_token}/download")
        assert r.status_code == 200
        assert f"{name}/in.txt" in zipfile.ZipFile(io.BytesIO(r.content)).namelist()
        r = anon.get(f"{base}/s/{folder_token}/download", params={"path": "/", "files": "in.txt"})
        assert r.content == b"inner"

        locked = link(f"/{name}.txt", password="Very-Long-Pass-1234")
        r = anon.get(f"{base}/s/{locked}/download", allow_redirects=False)
        assert r.status_code == 303 and f"/s/{locked}" in r.headers["Location"]
        assert anon.get(f"{base}/s/nosuchtoken{uuid.uuid4().hex[:6]}/download",
                        allow_redirects=False).status_code == 404
    finally:
        alice.delete(f"{home}/{name}.txt")
        alice.delete(f"{home}/{name}")
