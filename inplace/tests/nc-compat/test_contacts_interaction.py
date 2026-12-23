"""Sharing puts the recipient into "Recently contacted" (decision
``nc-contacts-interaction.md``).

Regression it would catch: the book existed but stayed empty, so phones
syncing it never saw the people a user shares with, as they did on
Nextcloud. Pinned on both targets: an account share adds ``FN`` and
``CLOUD``, a share by mail adds ``EMAIL``, and the card can be removed.
"""

from __future__ import annotations

import html
import re
import time
import uuid

import requests

OCS = {"OCS-APIRequest": "true"}
RECENT = "z-app-generated--contactsinteraction--recent"


def _cards(s, base, uid):
    r = s.request(
        "PROPFIND", f"{base}/remote.php/dav/addressbooks/users/{uid}/{RECENT}/",
        headers={"Depth": "1"},
        data='<d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:carddav">'
             '<d:prop><c:address-data/></d:prop></d:propfind>')
    assert r.status_code == 207, r.text
    text = html.unescape(r.text)
    out = {}
    for resp in re.findall(r"<\w+:response>(.*?)</\w+:response>", text, re.S):
        href = re.search(r"<\w+:href>([^<]+)</\w+:href>", resp).group(1)
        m = re.search(r"BEGIN:VCARD.*?END:VCARD", resp, re.S)
        if m:
            out[href] = m.group(0)
    return out


def _wait_for(s, base, uid, needle):
    for _ in range(20):
        for href, card in _cards(s, base, uid).items():
            if needle in card:
                return href, card
        time.sleep(1)
    raise AssertionError(f"{needle!r} never appeared in Recently contacted")


def test_sharing_fills_recently_contacted(target):
    base = target["base_url"]
    alice, bob = target["users"]["Alice"], target["users"]["bob"]
    s = requests.Session()
    s.auth = (alice["login"], alice["app_password"])
    s.headers.update(OCS)
    tag = uuid.uuid4().hex[:8]
    name = f"ci-{tag}.txt"
    assert s.put(f"{base}/remote.php/dav/files/{alice['login']}/{name}", data=b"x").status_code == 201
    mail = f"ci-{tag}@example.org"
    shares = []
    try:
        r = s.post(f"{base}/ocs/v2.php/apps/files_sharing/api/v1/shares",
                   params={"format": "json"},
                   data={"path": f"/{name}", "shareType": 0, "shareWith": bob["login"]})
        assert r.status_code == 200, r.text
        shares.append(r.json()["ocs"]["data"]["id"])
        href, card = _wait_for(s, base, alice["login"], f"CLOUD:{bob['login']}@")
        assert re.search(r"^FN:.+$", card, re.M), card
        assert "CATEGORIES:Recently contacted" in card
        # Regression: only the empty book said so, and phones offered to edit
        # the cards once there were some.
        r = s.request("PROPFIND", f"{base}{href.rsplit('/', 1)[0]}/", headers={"Depth": "0"},
                      data='<d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">'
                           '<d:prop><oc:read-only/></d:prop></d:propfind>')
        assert re.search(r"<(\w+):read-only[^>]*>1</\1:read-only>", r.text), r.text
        # The owner may remove it, as Nextcloud allows.
        assert s.delete(f"{base}{href}").status_code == 204

        r = s.post(f"{base}/ocs/v2.php/apps/files_sharing/api/v1/shares",
                   params={"format": "json"},
                   data={"path": f"/{name}", "shareType": 4, "shareWith": mail})
        assert r.status_code == 200, r.text
        shares.append(r.json()["ocs"]["data"]["id"])
        href, card = _wait_for(s, base, alice["login"], f"EMAIL:{mail}")
        assert s.delete(f"{base}{href}").status_code == 204
    finally:
        # Removing the share also removes the recipient's notification.
        for sid in shares:
            s.delete(f"{base}/ocs/v2.php/apps/files_sharing/api/v1/shares/{sid}", params={"format": "json"})
        s.delete(f"{base}/remote.php/dav/files/{alice['login']}/{name}")
        # Enoiko tells bob about the share (Nextcloud does not); the diff of
        # bob's notifications later expects none.
        requests.delete(f"{base}/ocs/v2.php/apps/notifications/api/v2/notifications",
                        auth=(bob["login"], bob["app_password"]), headers=OCS)
