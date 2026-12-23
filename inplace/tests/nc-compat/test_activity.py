"""The activity stream answers like Nextcloud's activity app.

The desktop client's activity tab, the phones and the web sidebar read
``/ocs/v2.php/apps/activity/api/v2/activity``. Regression it would catch:
Enoiko had no stream, so after the move every activity view was empty
(decision ``nc-activity.md``). Pins the entry shape for create, change,
rename, move, delete and restore, newest first, the paging headers, the
304 when nothing is left, the object filter and a 404 for an unknown
filter. Runs against the reference too.
"""

from __future__ import annotations

import re
import time
import uuid
from urllib.parse import quote

import pytest
import requests

API = "/ocs/v2.php/apps/activity/api/v2/activity"
OCS = {"OCS-APIRequest": "true"}


def _session(target, uid):
    cred = target["users"][uid]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    return s


def _stream(s, base, path="", **params):
    params.setdefault("format", "json")
    return s.get(f"{base}{API}{path}", params=params, headers=OCS)


def _wait_for(s, base, since, n):
    """The first ``n`` entries above ``since``, oldest first; fan-out is
    asynchronous. ``sort=asc`` picks upwards but lists newest first."""
    for _ in range(40):
        r = _stream(s, base, since=since, sort="asc", limit=50)
        if r.status_code == 200 and len(r.json()["ocs"]["data"]) >= n:
            got = r.json()["ocs"]["data"]
            ids = [e["activity_id"] for e in got]
            assert ids == sorted(ids, reverse=True), ids
            return got[::-1][:n]
        time.sleep(0.5)
    raise AssertionError(f"fewer than {n} activities after {since}")


def _newest(s, base):
    r = _stream(s, base, limit=1)
    if r.status_code == 304:
        return 0
    assert r.status_code == 200, r.text
    return int(r.headers["X-Activity-First-Known"])


@pytest.mark.parametrize("uid", ["bob", "Alice"])
def test_stream_of_own_file_changes(target, uid):
    base = target["base_url"]
    s = _session(target, uid)
    files = f"{base}/remote.php/dav/files/{uid}"
    tag = uuid.uuid4().hex[:8]
    a, b, d = f"act-{tag}-a.txt", f"act-{tag}-b.txt", f"act-{tag}-dir"
    since = _newest(s, base)

    assert s.put(f"{files}/{a}", data=b"one").status_code == 201
    assert s.put(f"{files}/{a}", data=b"two").status_code == 204
    assert s.request("MOVE", f"{files}/{a}", headers={"Destination": f"{files}/{b}"}).status_code == 201
    assert s.request("MKCOL", f"{files}/{d}").status_code == 201
    assert s.request("MOVE", f"{files}/{b}", headers={"Destination": f"{files}/{d}/{b}"}).status_code == 201
    assert s.request("DELETE", f"{files}/{d}").status_code == 204

    got = _wait_for(s, base, since, 6)
    seen = [(e["type"], e["subject_rich"][0]) for e in got]
    assert seen == [
        ("file_created", "You created {file}"),
        ("file_changed", "You changed {file}"),
        ("file_changed", "You renamed {oldfile} to {newfile}"),
        ("file_created", "You created {file}"),
        ("file_changed", "You moved {oldfile} to {newfile}"),
        ("file_deleted", "You deleted {file}"),
    ], seen

    created, renamed, moved = got[0], got[2], got[4]
    assert created["subject"] == f"You created {a}"
    assert created["app"] == "files" and created["object_type"] == "files"
    assert created["object_name"] == f"/{a}"
    assert created["user"] == uid
    f = created["subject_rich"][1]["file"]
    assert f["type"] == "file" and f["name"] == a and f["path"] == a
    # Links carry the instance's configured address; compare the path.
    assert f["link"].endswith(f"/f/{f['id']}")
    assert created["object_id"] == int(f["id"])
    assert created["icon"].endswith("/apps/files/img/add-color.svg")
    assert re.fullmatch(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\+00:00", created["datetime"])

    assert renamed["subject"] == f"You renamed {a} to {b}"
    assert moved["subject"] == f"You moved {b} to {d}"
    assert moved["subject_rich"][1]["newfile"]["path"] == d
    assert moved["link"].endswith(f"/apps/files/?dir=/{d}")

    # Restore from the trash.
    r = s.request("PROPFIND", f"{base}/remote.php/dav/trashbin/{uid}/trash", headers={"Depth": "1"})
    href = re.search(rf"<d:href>([^<]*/{re.escape(d)}\.d\d+/?)</d:href>", r.text).group(1)
    last = got[-1]["activity_id"]
    restore = f"{base}/remote.php/dav/trashbin/{uid}/restore/{d}"
    assert s.request("MOVE", f"{base}{href}", headers={"Destination": restore}).status_code == 201
    (restored,) = _wait_for(s, base, last, 1)
    assert restored["type"] == "file_restored"
    assert restored["subject"] == f"You restored {d}"
    assert restored["icon"].endswith("/core/img/actions/history.svg")
    s.request("DELETE", f"{files}/{d}")


def test_move_under_a_new_name(target):
    """A move that also renames is one entry that names the item, not the
    folder it went to, and links are URL-encoded. Regression it would catch:
    the entry read "You moved a.txt to <folder>", losing the new name."""
    base = target["base_url"]
    s = _session(target, "Alice")
    files = f"{base}/remote.php/dav/files/Alice"
    tag = uuid.uuid4().hex[:8]
    a, d = f"act-{tag}-a.txt", f"act {tag} é"
    since = _newest(s, base)
    # The change in between keeps Nextcloud from folding the two created.
    assert s.put(f"{files}/{a}", data=b"one").status_code == 201
    assert s.put(f"{files}/{a}", data=b"two").status_code == 204
    assert s.request("MKCOL", f"{files}/{quote(d)}").status_code == 201
    to = f"{files}/{quote(d)}/b.txt"
    assert s.request("MOVE", f"{files}/{a}", headers={"Destination": to}).status_code == 201
    try:
        # An entry of the test before may still arrive: only count ours.
        ours = []
        for _ in range(40):
            r = _stream(s, base, since=since, sort="asc", limit=50)
            got = r.json()["ocs"]["data"] if r.status_code == 200 else []
            ours = [e for e in got if tag in e["subject"]]
            if len(ours) >= 4:
                break
            time.sleep(0.5)
        moved, _, _, created = ours
        assert moved["subject"] == f"You moved {a} to {d}/b.txt"
        assert moved["subject_rich"][1]["newfile"]["id"] == str(created["object_id"])
        assert moved["link"].endswith(f"/apps/files/?dir=/{quote(d)}")
    finally:
        s.request("DELETE", f"{files}/{quote(d)}")


def test_paging_headers_and_end(target):
    base = target["base_url"]
    s = _session(target, "bob")
    files = f"{base}/remote.php/dav/files/bob"
    tag = uuid.uuid4().hex[:8]
    a, b = f"page-{tag}-a.txt", f"page-{tag}-b.txt"
    since = _newest(s, base)
    # Three different kinds: Nextcloud folds a run of the same kind by the
    # same person into one entry ("You created a, b and c").
    assert s.put(f"{files}/{a}", data=b"x").status_code == 201
    assert s.put(f"{files}/{a}", data=b"y").status_code == 204
    assert s.request("DELETE", f"{files}/{a}").status_code == 204
    _wait_for(s, base, since, 3)

    r = _stream(s, base, limit=2)
    assert r.status_code == 200
    ids = [e["activity_id"] for e in r.json()["ocs"]["data"]]
    assert ids == sorted(ids, reverse=True) and len(ids) == 2
    assert int(r.headers["X-Activity-First-Known"]) == ids[0]
    assert int(r.headers["X-Activity-Last-Given"]) == ids[1]
    # The host is the instance's configured address, which the test may
    # reach by another name.
    assert re.fullmatch(
        rf"<https?://[^/]+{API}\?since={ids[1]}&limit=2&sort=desc&format=json>; rel=\"next\"",
        r.headers["Link"],
    ), r.headers["Link"]
    # With `since` there is no first known; going down from there.
    r = _stream(s, base, since=ids[0], limit=1)
    assert "X-Activity-First-Known" not in r.headers
    assert [e["activity_id"] for e in r.json()["ocs"]["data"]] == [ids[1]]
    # Nothing newer than the newest: 304, no body.
    r = _stream(s, base, since=ids[0], sort="asc")
    assert r.status_code == 304 and not r.content


def test_object_filter_and_filters(target):
    base = target["base_url"]
    s = _session(target, "bob")
    files = f"{base}/remote.php/dav/files/bob"
    name = f"obj-{uuid.uuid4().hex[:8]}.txt"
    since = _newest(s, base)
    assert s.put(f"{files}/{name}", data=b"x").status_code == 201
    assert s.put(f"{files}/{name}", data=b"y").status_code == 204
    got = _wait_for(s, base, since, 2)
    fid = got[0]["object_id"]
    assert got[1]["object_id"] == fid

    r = _stream(s, base, "/filter", object_type="files", object_id=fid)
    assert r.status_code == 200
    assert {e["object_id"] for e in r.json()["ocs"]["data"]} == {fid}
    assert len(r.json()["ocs"]["data"]) == 2

    assert _stream(s, base, "/bogus").status_code == 404
    r = _stream(s, base, "/filters")
    ids = [f["id"] for f in r.json()["ocs"]["data"]]
    assert ids[:4] == ["all", "focused", "self", "by"] and "files" in ids
    s.request("DELETE", f"{files}/{name}")


def test_shared_folder_reaches_both_sides(target):
    """A share and the changes inside it reach the sharer and the recipient.

    Regression it would catch: activity reached the owner only, so a
    recipient never saw that a file appeared in a folder shared with them,
    and the owner never saw who added it. Each side sees its own path.
    """
    from test_share_mounts import _share

    base = target["base_url"]
    bob, alice = _session(target, "bob"), _session(target, "Alice")
    alice_uid = target["users"]["Alice"]["login"]
    d = f"actshare-{uuid.uuid4().hex[:8]}"
    bob_since, alice_since = _newest(bob, base), _newest(alice, base)
    assert bob.request("MKCOL", f"{base}/remote.php/dav/files/bob/{d}").status_code == 201
    _share(target, "bob", "Alice", d)

    _wait_for(bob, base, bob_since, 2)
    r = _stream(bob, base, since=bob_since, sort="asc", limit=50)
    got = r.json()["ocs"]["data"][::-1]
    found = [e for e in got if e["type"] == "shared"]
    assert len(found) == 1, [e["subject"] for e in got]
    shared = found[0]
    assert shared["app"] == "files_sharing"
    assert shared["subject_rich"][0] == "You shared {file} with {user}"
    assert shared["subject_rich"][1]["user"]["id"] == alice_uid
    assert re.fullmatch(rf"You shared {d} with @.+", shared["subject"])
    assert shared["icon"].endswith("/core/img/actions/share.svg")
    assert shared["link"].endswith(f"/apps/files/?dir=/{d}")

    (incoming,) = _wait_for(alice, base, alice_since, 1)
    assert incoming["subject_rich"][0] == "{actor} shared {file} with you"
    assert incoming["subject"] == f"@bob shared {d} with you"
    assert incoming["user"] == "bob"
    assert incoming["subject_rich"][1]["file"]["path"] == d

    # Alice adds a file through her mount; both streams name it.
    alice_since = incoming["activity_id"]
    bob_since = shared["activity_id"]
    url = f"{base}/remote.php/dav/files/{alice_uid}/{d}/from-alice.txt"
    assert alice.put(url, data=b"x").status_code == 201
    (mine,) = _wait_for(alice, base, alice_since, 1)
    assert mine["subject"] == f"You created {d}/from-alice.txt"
    (theirs,) = _wait_for(bob, base, bob_since, 1)
    assert theirs["subject_rich"][0] == "{user} created {file}"
    assert theirs["user"] == alice_uid
    assert theirs["subject_rich"][1]["file"]["path"] == f"{d}/from-alice.txt"
    bob.request("DELETE", f"{base}/remote.php/dav/files/bob/{d}")
    # The share also notified Alice; later tests compare her notifications.
    alice.delete(f"{base}/ocs/v2.php/apps/notifications/api/v2/notifications", headers=OCS)


def _comments_since(s, base, since, n):
    """The first ``n`` comment entries above ``since``, oldest first."""
    for _ in range(40):
        r = _stream(s, base, "/comments", since=since, sort="asc", limit=50)
        if r.status_code == 200 and len(r.json()["ocs"]["data"]) >= n:
            return r.json()["ocs"]["data"][::-1][:n]
        time.sleep(0.5)
    raise AssertionError(f"fewer than {n} comment activities after {since}")


def test_comment_reaches_both_sides(target):
    """A comment on a shared file lands in the comments stream of both sides.

    Regression it would catch: comments were served over DAV but never
    reached the activity stream, so the sidebar's activity tab and the
    "Comments" filter stayed empty after the move. Pins the comments app's
    shape (no ``@`` in the plain subject, the text as the message, an empty
    message once the comment is deleted) and that the "File changes" filter
    leaves comments out.
    """
    from test_share_mounts import _share

    base = target["base_url"]
    bob, alice = _session(target, "bob"), _session(target, "Alice")
    alice_uid = target["users"]["Alice"]["login"]
    d = f"actcom-{uuid.uuid4().hex[:8]}"
    bob_dir = f"{base}/remote.php/dav/files/bob/{d}"
    assert bob.request("MKCOL", bob_dir).status_code == 201
    assert bob.put(f"{bob_dir}/c.txt", data=b"x").status_code == 201
    _share(target, "bob", "Alice", d)
    p = bob.request(
        "PROPFIND",
        f"{bob_dir}/c.txt",
        headers={"Depth": "0"},
        data='<?xml version="1.0"?><d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">'
        "<d:prop><oc:fileid/></d:prop></d:propfind>",
    )
    fid = re.search(r"<oc:fileid>(\d+)</oc:fileid>", p.text).group(1)
    bob_since, alice_since = _newest(bob, base), _newest(alice, base)

    url = f"{base}/remote.php/dav/comments/files/{fid}"
    r = bob.post(url, json={"actorType": "users", "verb": "comment", "message": "hello there"})
    assert r.status_code == 201, r.text
    comment_url = r.headers["Content-Location"]

    (mine,) = _comments_since(bob, base, bob_since, 1)
    assert mine["app"] == "comments" and mine["type"] == "comments"
    assert mine["subject_rich"][0] == "You commented on {file}"
    assert mine["subject"] == f"You commented on {d}/c.txt"
    assert mine["message"] == "hello there"
    assert mine["user"] == "bob"
    assert mine["object_type"] == "files" and str(mine["object_id"]) == fid
    assert mine["icon"].endswith("/core/img/actions/comment.svg")

    (theirs,) = _comments_since(alice, base, alice_since, 1)
    assert theirs["subject_rich"][0] == "{author} commented on {file}"
    assert theirs["subject_rich"][1]["author"]["id"] == "bob"
    assert theirs["subject_rich"][1]["file"]["path"] == f"{d}/c.txt"
    assert theirs["subject"] == f"bob commented on {d}/c.txt"
    assert theirs["message"] == "hello there"

    files = _stream(bob, base, "/files", since=bob_since, sort="asc", limit=50)
    if files.status_code == 200:
        assert all(e["type"] != "comments" for e in files.json()["ocs"]["data"])

    # A deleted comment keeps its entry, with the text gone.
    if comment_url.startswith("/"):
        comment_url = base + comment_url
    assert bob.delete(comment_url).status_code == 204
    r = _stream(alice, base, "/comments", since=alice_since, sort="asc", limit=50)
    assert [e["message"] for e in r.json()["ocs"]["data"]] == [""]
    bob.request("DELETE", bob_dir)
    alice.delete(f"{base}/ocs/v2.php/apps/notifications/api/v2/notifications", headers=OCS)


def test_an_entry_of_a_deleted_account_does_not_stop_the_stream(target):
    """Regression: a queued change whose actor was deleted before the worker
    ran broke the whole batch on ``nc_activity_actor_fkey``, and since the
    worker retried the same batch, nobody got activity any more (seen in
    CI as "activity not fanned out" every few seconds). Enoiko only: the
    queue is the layer's."""
    import os
    import shlex
    import subprocess

    if target.get("target") != "enoiko" or not os.environ.get("NC_COMPAT_PSQL"):
        pytest.skip("plants a row in the layer's queue (NC_COMPAT_PSQL, Enoiko)")
    base = target["base_url"]
    uid = target["users"]["bob"]["login"]
    s = _session(target, "bob")
    since = _newest(s, base)
    sql = f"""INSERT INTO inplace.nc_activity_queue
                  (object_kind, object_id, kind, actor, drive_id, name, dir, parent)
              SELECT 'folder', d.root_folder_id, 'created', gen_random_uuid(), d.id,
                     'gone', '', d.root_folder_id
                FROM storage.drives d JOIN auth.users u ON u.id = d.default_for_user
               WHERE lower(u.username) = lower('{uid}');"""
    subprocess.run([*shlex.split(os.environ["NC_COMPAT_PSQL"]), "-v", "ON_ERROR_STOP=1", "-q"],
                   input=sql, text=True, check=True, capture_output=True)
    name = f"act-{uuid.uuid4().hex[:8]}.txt"
    assert s.put(f"{base}/remote.php/dav/files/{uid}/{name}", data=b"x").status_code == 201
    import json
    for _ in range(40):
        r = _stream(s, base, since=since, sort="asc", limit=50)
        if r.status_code == 200 and name in json.dumps(r.json()["ocs"]["data"]):
            return
        time.sleep(0.5)
    raise AssertionError(f"no activity for {name}")
