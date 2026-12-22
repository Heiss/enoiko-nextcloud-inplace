"""Comments on files are read and written like with Nextcloud's comments app.

The files sidebar of the web UI and the apps' details view use
``/remote.php/dav/comments/files/<fileid>`` and read ``oc:comments-*``
in PROPFIND. Regression it would catch: the endpoint answered 404 and
the props said "no comments", so comments vanished after the move
(decision ``nc-comments.md``). Runs against the reference too.
"""

from __future__ import annotations

import re
import uuid

import requests

from test_share_mounts import _share

OCS = {"OCS-APIRequest": "true"}
FILE_PROPS = ('<?xml version="1.0"?><d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">'
              "<d:prop><oc:fileid/><oc:comments-count/><oc:comments-unread/><oc:comments-href/>"
              "</d:prop></d:propfind>")
REPORT = ('<?xml version="1.0"?><oc:filter-comments xmlns:D="DAV:" '
          'xmlns:oc="http://owncloud.org/ns"><oc:limit>{limit}</oc:limit>'
          "<oc:offset>{offset}</oc:offset></oc:filter-comments>")


def _session(target, uid):
    cred = target["users"][uid]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    return s


def _prop(text, name, ns="oc"):
    m = re.search(rf"<{ns}:{name}>([^<]*)</{ns}:{name}>", text)
    return m.group(1) if m else None


def _post(s, url, message):
    return s.post(url, json={"actorType": "users", "verb": "comment", "message": message})


def test_comment_round_trip(target):
    base = target["base_url"]
    bob, alice = _session(target, "bob"), _session(target, "Alice")
    alice_uid = target["users"]["Alice"]["login"]
    d = f"cdir-{uuid.uuid4().hex[:8]}"
    bob_dir = f"{base}/remote.php/dav/files/bob/{d}"
    assert bob.request("MKCOL", bob_dir).status_code == 201
    assert bob.put(f"{bob_dir}/c.txt", data=b"x").status_code == 201
    p = bob.request("PROPFIND", f"{bob_dir}/c.txt", headers={"Depth": "0"}, data=FILE_PROPS)
    fid = _prop(p.text, "fileid")
    assert _prop(p.text, "comments-count") == "0"
    assert _prop(p.text, "comments-href").endswith(f"/remote.php/dav/comments/files/{fid}")
    url = f"{base}/remote.php/dav/comments/files/{fid}"

    # Nobody without access learns anything.
    assert alice.request("PROPFIND", url, headers={"Depth": "1"}).status_code == 404
    assert _post(alice, url, "x").status_code == 404

    r = _post(bob, url, f"hello @{alice_uid}")
    assert r.status_code == 201, r.text
    first = r.headers["Content-Location"].rstrip("/").rsplit("/", 1)[1]
    assert r.headers["Content-Location"].endswith(f"/comments/files/{fid}/{first}")
    assert _post(bob, url, "").status_code == 201
    assert _post(bob, url, "x" * 1001).status_code == 400
    assert bob.post(url, json={"message": "no verb"}).status_code == 400
    assert bob.post(url, data="x", headers={"Content-Type": "application/xml"}).status_code == 415

    r = bob.request("REPORT", url, data=REPORT.format(limit=1, offset=1))
    assert r.status_code == 207
    assert _prop(r.text, "id") == first
    assert _prop(r.text, "message") == f"hello @{alice_uid}"
    assert _prop(r.text, "actorId") == "bob" and _prop(r.text, "actorType") == "users"
    assert _prop(r.text, "objectType") == "files" and _prop(r.text, "objectId") == fid
    assert _prop(r.text, "isUnread") == "false"
    assert _prop(r.text, "mentionId") == alice_uid
    assert _prop(r.text, "mentionType") == "user"
    r = bob.request("REPORT", url, data=REPORT.format(limit=5, offset=0))
    assert r.text.count("<d:response>") == 2
    assert bob.request("REPORT", url, data=REPORT.format(limit=5, offset=9)).text.count("<d:response>") == 0

    p = bob.request("PROPFIND", f"{bob_dir}/c.txt", headers={"Depth": "0"}, data=FILE_PROPS)
    assert (_prop(p.text, "comments-count"), _prop(p.text, "comments-unread")) == ("2", "0")

    # Alice, once she can read the file: unread until she marks it read,
    # and notified of the mention.
    _share(target, "bob", "Alice", d)
    alice_file = f"{base}/remote.php/dav/files/{alice_uid}/{d}/c.txt"
    p = alice.request("PROPFIND", alice_file, headers={"Depth": "0"}, data=FILE_PROPS)
    assert (_prop(p.text, "comments-count"), _prop(p.text, "comments-unread")) == ("2", "2")
    r = alice.request("PROPFIND", url, headers={"Depth": "1"})
    assert r.status_code == 207 and "<oc:isUnread>true</oc:isUnread>" in r.text
    r = alice.request("PROPPATCH", url, data=(
        '<?xml version="1.0"?><d:propertyupdate xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">'
        "<d:set><d:prop><oc:readMarker>Thu, 01 Jan 2099 00:00:00 GMT</oc:readMarker></d:prop></d:set>"
        "</d:propertyupdate>"))
    assert r.status_code == 207 and "200 OK" in r.text
    p = alice.request("PROPFIND", alice_file, headers={"Depth": "0"}, data=FILE_PROPS)
    assert _prop(p.text, "comments-unread") == "0"
    notes = alice.get(f"{base}/ocs/v2.php/apps/notifications/api/v2/notifications",
                      headers=OCS, params={"format": "json"}).json()["ocs"]["data"]
    mention = [n for n in notes if n["app"] == "comments" and n["object_id"] == first]
    assert len(mention) == 1, notes
    assert mention[0]["subjectRich"] == '{user} mentioned you in a comment on "{file}"'
    assert mention[0]["messageRich"] == "hello {mention-user1}"

    # Only the author edits or deletes.
    edit = ('<?xml version="1.0"?><d:propertyupdate xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">'
            "<d:set><d:prop><oc:message>{}</oc:message></d:prop></d:set></d:propertyupdate>")
    r = alice.request("PROPPATCH", f"{url}/{first}", data=edit.format("hacked"))
    assert r.status_code == 403 and "Only authors are allowed to edit their comment." in r.text
    assert alice.delete(f"{url}/{first}").status_code == 403
    r = bob.request("PROPPATCH", f"{url}/{first}", data=edit.format("edited"))
    assert r.status_code == 207 and "200 OK" in r.text
    r = bob.request("REPORT", url, data=REPORT.format(limit=1, offset=1))
    assert _prop(r.text, "message") == "edited"
    assert bob.delete(f"{url}/{first}").status_code == 204
    p = bob.request("PROPFIND", f"{bob_dir}/c.txt", headers={"Depth": "0"}, data=FILE_PROPS)
    assert _prop(p.text, "comments-count") == "1"

    alice.delete(f"{base}/ocs/v2.php/apps/notifications/api/v2/notifications", headers=OCS)
    bob.request("DELETE", bob_dir)
