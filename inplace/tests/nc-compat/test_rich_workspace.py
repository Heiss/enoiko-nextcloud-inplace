"""The text of a folder's ``Readme.md`` stands above its listing in the apps.

Regression it would catch: ``nc:rich-workspace`` empty on every folder and
404 on ``apps/text/workspace``, so the descriptions people wrote in
Nextcloud were gone from their phones (decision ``nc-rich-workspace.md``).
Runs against the reference too.
"""

from __future__ import annotations

import uuid
import xml.etree.ElementTree as ET

import pytest

from test_direct_editing import _local, _session

NC = "{http://nextcloud.org/ns}"
API = "/ocs/v2.php/apps/text/workspace"
ASK = ('<?xml version="1.0"?><d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns"'
       ' xmlns:nc="http://nextcloud.org/ns"><d:prop><oc:fileid/>{}</d:prop></d:propfind>')
NAMES = ("rich-workspace", "rich-workspace-file", "rich-workspace-flat", "rich-workspace-file-flat")


@pytest.fixture()
def folder(target):
    s = _session(target, "Alice")
    login = target["users"]["Alice"]["login"]
    s.top = f"rw-{uuid.uuid4().hex[:8]}"
    s.api = target["base_url"] + API
    s.url = f"{target['base_url']}/remote.php/dav/files/{login}/{s.top}"
    # `format=json` is for OCS only.
    s.params = {}
    assert s.request("MKCOL", s.url).status_code == 201
    yield s
    s.delete(s.url)


def _props(s, url, depth="0", names=NAMES):
    r = s.request("PROPFIND", url, headers={"Depth": depth},
                  data=ASK.format("".join(f"<nc:{n}/>" for n in names)))
    assert r.status_code == 207, r.text
    out = {}
    for resp in ET.fromstring(r.content):
        ok = next(p for p in resp.findall("{DAV:}propstat") if " 200 " in p.find("{DAV:}status").text)
        found = {n: ok.find(f"{{DAV:}}prop/{NC}{n}") for n in names}
        name = resp.find("{DAV:}href").text.rstrip("/").rsplit("/", 1)[-1]
        out[name] = {n: e.text or "" for n, e in found.items() if e is not None}
        out[name]["id"] = ok.find("{DAV:}prop/{http://owncloud.org/ns}fileid").text
    return out


def _find(s, path, status=200):
    r = s.get(s.api, params={"format": "json", "path": path})
    assert r.status_code == status, r.text
    return r.json()["ocs"]["data"]


def test_the_text_comes_with_the_listing(folder):
    s = folder
    text = "# Höhe & <b>Breite</b>\n\n- eins\n"
    assert s.request("MKCOL", f"{s.url}/sub").status_code == 201
    assert _props(s, s.url)[s.top] == {**dict.fromkeys(NAMES, ""), "id": _props(s, s.url)[s.top]["id"]}

    # In a folder in the listing, and in the listed one itself.
    for at in (s.url, f"{s.url}/sub"):
        assert s.put(f"{at}/README.md", data=text.encode()).status_code == 201
    listing = _props(s, s.url, "1")
    number = listing["README.md"]["id"]
    assert listing[s.top] | {"id": ""} == {
        "rich-workspace": text, "rich-workspace-file": number,
        "rich-workspace-flat": text, "rich-workspace-file-flat": number, "id": ""}
    assert listing["sub"]["rich-workspace"] == text
    assert listing["sub"]["rich-workspace-file"] not in ("", number)
    assert "rich-workspace" not in listing["README.md"] or not listing["README.md"]["rich-workspace"]

    # The first of the names counts, a folder of that name does not.
    assert s.put(f"{s.url}/Readme.md", data=b"first").status_code == 201
    assert s.request("MKCOL", f"{s.url}/sub/Readme.md").status_code == 201
    listing = _props(s, s.url, "1")
    assert listing[s.top]["rich-workspace"] == "first"
    assert listing["sub"]["rich-workspace"] == text
    # In the trash it describes nothing.
    assert s.delete(f"{s.url}/Readme.md").status_code == 204
    assert _props(s, s.url)[s.top]["rich-workspace"] == text


def test_a_character_xml_has_no_way_to_write(folder, target):
    """Nextcloud's own listing is broken by such a text, so Enoiko only."""
    if target["target"] != "enoiko":
        pytest.skip("Nextcloud answers XML nobody can read")
    s = folder
    assert s.put(f"{s.url}/Readme.md", data=b"a\x00\x1bb \xff").status_code == 201
    assert _props(s, s.url)[s.top]["rich-workspace"] == "ab \ufffd"


def test_find_and_open(folder, target):
    s = folder
    nothing = _find(s, f"/{s.top}", 404)
    assert nothing == {"message": "No workspace file found", "folder": {"permissions": 31}}
    assert _find(s, f"/{s.top}/none", 404) == {"message": "No workspace file found"}

    # Opening makes the file.
    r = s.post(f"{s.api}/direct", params={"format": "json"}, data={"path": f"/{s.top}"})
    assert r.status_code == 200, r.text
    assert s.get(_local(target, r.json()["ocs"]["data"]["url"])).status_code == 200
    r = s.get(f"{s.url}/Readme.md")
    assert (r.status_code, r.content) == (200, b"")
    number = _props(s, s.url)[s.top]["rich-workspace-file"]
    assert _find(s, f"/{s.top}") == {
        "file": {"id": int(number), "mimetype": "text/markdown", "name": "Readme.md",
                 "path": f"/{s.top}/Readme.md"},
        "folder": {"permissions": 31}}
    # And opens the one that is there.
    r = s.post(f"{s.api}/direct", params={"format": "json"}, data={"path": f"/{s.top}"})
    assert r.status_code == 200, r.text
    assert set(_props(s, s.url, "1")) == {s.top, "Readme.md"}

    r = s.post(f"{s.api}/direct", params={"format": "json"}, data={"path": f"/{s.top}/none"})
    assert r.status_code == 403
    assert r.json()["ocs"]["data"] == "Failed to create file"
    r = s.get(s.api, params={"format": "json", "path": f"/{s.top}/Readme.md"})
    assert r.status_code == 404 and "folder" not in r.json()["ocs"]["data"]
