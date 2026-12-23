"""Rules that tag files on their own: ``files_automatedtagging`` 6.0.1.

An administrator describes files (name, type, size, time, client, group …)
and the tags they get; users can have rules of their own. Regression it
would catch: Enoiko answered 404 to the rules' API and no uploaded file was
ever tagged by a rule (decision ``nc-flow.md``). Pins the API's shapes and
messages, every condition with its operators, and which changes a rule
looks at. Runs against the reference too, whose behaviour it was written
from.

Enoiko tags a moment after the write, Nextcloud within it, so a tag that
should come is waited for, and one that should not is looked for only after
a second rule has tagged the same file.
"""

from __future__ import annotations

import json
import re
import time
import uuid
from datetime import datetime, timedelta, timezone

import pytest
import requests

HEADERS = {"OCS-APIRequest": "true", "Accept": "application/json"}
OPERATION = "OCA\\FilesAutomatedTagging\\Operation"
ENTITY = "OCA\\WorkflowEngine\\Entity\\File"
CHECK = "OCA\\WorkflowEngine\\Check\\"
IDS = ('<d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">'
       "<d:prop><oc:id/><oc:fileid/></d:prop></d:propfind>")


def _session(target, uid, secret="app_password"):
    s = requests.Session()
    s.auth = (target["users"][uid]["login"], target["users"][uid][secret])
    s.headers.update(HEADERS)
    return s


def _checks(*checks):
    return [{"class": CHECK + c, "operator": o, "value": v} for c, o, v in checks]


def _body(tags, *checks, **more):
    return {"class": OPERATION, "name": "", "checks": _checks(*checks),
            "operation": ",".join(tags), "entity": ENTITY, "events": [], **more}


def _message(r):
    return r.json()["ocs"]["meta"]["message"]


class Flow:
    """A folder of Alice's, and the rules and tags of one test."""

    def __init__(self, target):
        self.base = target["base_url"]
        self.api = f"{self.base}/ocs/v2.php/apps/workflowengine/api/v1/workflows"
        # Rules need the password; Enoiko takes it nowhere else.
        self.keeper = _session(target, "admin", "password")
        self.admin = _session(target, "admin")
        self.alice = _session(target, "Alice")
        self.files = f"{self.base}/remote.php/dav/files/{self.alice.auth[0]}"
        self.dir = f"flow-{uuid.uuid4().hex[:8]}"
        self.rules, self.made = [], []
        assert self.alice.request("MKCOL", f"{self.files}/{self.dir}").status_code == 201

    def tag(self, **more):
        r = self.admin.post(f"{self.base}/remote.php/dav/systemtags/", json={
            "name": f"flow-{uuid.uuid4().hex[:10]}", "userVisible": True,
            "userAssignable": True, **more})
        assert r.status_code == 201, r.text
        self.made.append(r.headers["Content-Location"].rsplit("/", 1)[1])
        return self.made[-1]

    def rule(self, *checks, tags=None):
        tags = tags or [self.tag()]
        r = self.keeper.post(f"{self.api}/global", json=_body(tags, *checks))
        assert r.status_code == 200, f"{checks}: {r.text}"
        self.rules.append(r.json()["ocs"]["data"]["id"])
        return tags[0]

    def clear(self):
        for rule in self.rules:
            self.keeper.delete(f"{self.api}/global/{rule}")
        self.rules = []

    def close(self):
        self.clear()
        for tag in self.made:
            self.admin.delete(f"{self.base}/remote.php/dav/systemtags/{tag}")
        self.alice.delete(f"{self.files}/{self.dir}")

    def put(self, path, data=b"hello", **headers):
        r = self.alice.put(f"{self.files}/{self.dir}/{path}", data=data, headers=headers)
        assert r.status_code in (201, 204), r.text

    def dav(self, method, path, to=None):
        headers = {"Destination": f"{self.files}/{self.dir}/{to}"} if to else {}
        r = self.alice.request(method, f"{self.files}/{self.dir}/{path}", headers=headers)
        assert r.status_code in (201, 204), r.text

    def id(self, path):
        r = self.alice.request("PROPFIND", f"{self.files}/{self.dir}/{path}",
                               data=IDS, headers={"Depth": "0"})
        return re.search(r"<oc:fileid>(\d+)", r.text)[1]

    def tags(self, path):
        r = self.admin.request(
            "PROPFIND", f"{self.base}/remote.php/dav/systemtags-relations/files/{self.id(path)}",
            data=IDS, headers={"Depth": "1"})
        if r.status_code == 404:  # not the administrator's file
            r = self.alice.request("PROPFIND", r.url, data=IDS, headers={"Depth": "1"})
        return set(re.findall(r"<oc:id>(\d+)", r.text))

    def tagged(self, path, wanted):
        """The item's tags, once ``wanted`` is among them."""
        end = time.monotonic() + 10
        while True:
            tags = self.tags(path)
            if wanted in tags or time.monotonic() > end:
                return tags
            time.sleep(0.1)


@pytest.fixture
def flow(target):
    f = Flow(target)
    yield f
    f.close()


def test_api(target, flow):
    tag = flow.tag()
    everyone = f"{flow.api}/global"
    token = flow.admin
    name = ("FileName", "is", "a.txt")

    r = flow.keeper.post(everyone, json=_body([tag], name, name="A rule"))
    assert r.status_code == 200, r.text
    made = r.json()["ocs"]["data"]
    flow.rules.append(made["id"])
    assert made == {"id": made["id"], "class": OPERATION, "name": "A rule",
                    "checks": _checks(name), "operation": tag, "entity": ENTITY, "events": []}

    listed = token.get(everyone).json()["ocs"]["data"][OPERATION]
    assert {**made, "scope_type": 0, "scope_actor_id": ""} in listed
    of_class = token.get(f"{everyone}/{OPERATION}").json()["ocs"]["data"]
    assert of_class == listed

    changed = _body([tag], ("FileSize", "less", "5 MB"), name="B")
    r = flow.keeper.put(f"{everyone}/{made['id']}", json=changed)
    assert r.status_code == 200 and r.json()["ocs"]["data"]["name"] == "B"

    # Who may not.
    assert requests.get(everyone, headers=HEADERS).status_code == 401
    r = flow.alice.get(everyone)
    assert (r.status_code, _message(r)) == (403, "Logged in account must be an admin")
    for r in (token.post(everyone, json=_body([tag], name)),
              token.delete(f"{everyone}/{made['id']}"),
              flow.alice.post(f"{flow.api}/user", json=_body([tag], name))):
        assert (r.status_code, _message(r)) == (403, "Password confirmation is required")
    assert flow.alice.get(f"{flow.api}/user").json()["ocs"]["data"] == []
    for r in (flow.keeper.put(f"{everyone}/99999999", json=_body([tag], name)),
              flow.keeper.delete(f"{everyone}/99999999")):
        assert (r.status_code, _message(r)) == (403, "Target operation not within scope")

    r = flow.keeper.delete(f"{everyone}/{made['id']}")
    assert r.status_code == 200 and r.json()["ocs"]["data"] is True


def test_refused_rules(flow):
    tag = flow.tag()
    name = ("FileName", "is", "a.txt")
    for body, message in [
        (_body([tag]), "At least one check needs to be provided"),
        (_body([], name), "No tags given"),
        (_body([tag, "99999999"], name), "At least one of the given tags is invalid"),
        (_body(["abc"], name), "At least one of the given tags is invalid"),
        *((_body([tag], check), message) for check, message in [
            (("FileName", "less", "x"), "The given operator is invalid"),
            (("FileName", "matches", "("), "The given regular expression is invalid"),
            (("FileSize", "less", "abc"), "The given file size is invalid"),
            (("RequestTime", "in", "x"), "The given time span is invalid"),
            (("UserGroupMembership", "is", "no-such-group"), "The given group does not exist"),
            (("RequestRemoteAddress", "matchesIPv4", "zz"), "The given IP range is invalid"),
            (("RequestRemoteAddress", "matchesIPv4", "::1/128"),
             "The given IP range is not valid for IPv4"),
            (("FileSystemTags", "is", "99999999"), "The given tag id is invalid"),
            (("FileName", "is", "x" * 3000), "The provided check value is too long"),
        ]),
    ]:
        r = flow.keeper.post(f"{flow.api}/global", json=body)
        assert (r.status_code, _message(r)) == (400, message), body


def _span(a, b):
    at = [(datetime.now(timezone.utc) + timedelta(hours=h)).strftime("%H:%M Etc/UTC")
          for h in (a, b)]
    return json.dumps(at, separators=(",", ":"))


ANDROID = {"User-Agent": "Mozilla/5.0 (Android) Nextcloud-android/3.29.0"}
CONDITIONS = [
    # condition, whether it holds for the 5 bytes of a.txt, headers
    (("FileName", "is", "A.TXT"), True, {}),
    (("FileName", "!is", "a.txt"), False, {}),
    (("FileName", "matches", "/^A/i"), True, {}),
    (("FileName", "matches", "#^a(?!\\.txt)#"), False, {}),
    (("FileName", "!matches", "/^b/"), True, {}),
    (("FileMimeType", "is", "text/plain"), True, {}),
    (("FileMimeType", "matches", "/^image\\//"), False, {}),
    (("FileSize", "less", "5 B"), False, {}),
    (("FileSize", "!less", "5 B"), True, {}),
    (("FileSize", "greater", "4 B"), True, {}),
    (("FileSize", "!greater", "1 kb"), True, {}),
    (("RequestTime", "in", _span(-1, 1)), True, {}),
    (("RequestTime", "in", _span(1, 2)), False, {}),
    (("RequestTime", "!in", _span(-1, 1)), False, {}),
    (("RequestURL", "is", "webdav"), True, {}),
    (("RequestURL", "matches", "/remote\\.php/"), True, {}),
    (("RequestUserAgent", "is", "android"), True, ANDROID),
    (("RequestUserAgent", "is", "desktop"), False, ANDROID),
    (("RequestUserAgent", "!is", "android"), True, {}),
    (("RequestRemoteAddress", "matchesIPv4", "192.0.2.0/24"), False, {}),
    (("RequestRemoteAddress", "!matchesIPv4", "192.0.2.0/24"), True, {}),
    (("UserGroupMembership", "is", "admin"), False, {}),
    (("UserGroupMembership", "!is", "admin"), True, {}),
]


def test_conditions(flow):
    wrong = []
    for i, (check, holds, headers) in enumerate(CONDITIONS):
        tag = flow.rule(check)
        always = flow.rule(("FileName", "matches", "/./"))
        flow.dav("MKCOL", str(i))
        flow.put(f"{i}/a.txt", **headers)
        tags = flow.tagged(f"{i}/a.txt", always)
        assert always in tags, check
        if (tag in tags) != holds:
            wrong.append(check)
        flow.clear()
    assert wrong == []


def test_all_conditions_have_to_hold(flow):
    both = flow.rule(("FileName", "is", "a.txt"), ("FileMimeType", "is", "text/plain"))
    one = flow.rule(("FileName", "is", "a.txt"), ("FileMimeType", "is", "image/png"))
    flow.put("a.txt")
    tags = flow.tagged("a.txt", both)
    assert both in tags and one not in tags


def test_changes_a_rule_looks_at(flow):
    for p in ("old.txt", "b.txt", "c.txt", "d.txt", "a.txt"):
        flow.put(p)
    flow.dav("MKCOL", "sub")
    flow.put("sub/a.txt")
    tag = flow.rule(("FileName", "is", "a.txt"))
    always = flow.rule(("FileName", "matches", "/./"))

    # A rule does not reach back to what is there already.
    assert not flow.tags("old.txt") & {tag, always}
    # Overwritten, copied, renamed.
    flow.put("a.txt", b"new")
    assert tag in flow.tagged("a.txt", tag)
    flow.dav("MKCOL", "copy")
    flow.dav("COPY", "b.txt", to="copy/a.txt")
    assert tag in flow.tagged("copy/a.txt", tag)
    assert tag not in flow.tags("b.txt")
    # Never at the name in between when a file is moved and renamed at once.
    between = flow.rule(("FileName", "is", "c.txt"))
    flow.dav("MKCOL", "move")
    flow.dav("MOVE", "c.txt", to="move/a.txt")
    assert tag in flow.tagged("move/a.txt", tag)
    assert between not in flow.tags("move/a.txt")
    # Every item of a copied folder, but only the folder itself when moved.
    flow.dav("COPY", "sub", to="sub-copy")
    assert tag in flow.tagged("sub-copy/a.txt", tag)
    flow.dav("MOVE", "sub", to="sub-moved")
    assert always in flow.tagged("sub-moved", always)
    assert tag not in flow.tags("sub-moved/a.txt")
    # A folder counts as an item, and when something is put into it.
    folder = flow.rule(("FileMimeType", "is", "httpd/unix-directory"))
    flow.dav("MKCOL", "made")
    assert folder in flow.tagged("made", folder)
    assert folder not in flow.tags("copy")
    flow.put("copy/new.txt")
    assert folder in flow.tagged("copy", folder)
    # Tagging is no change of the file.
    r = flow.alice.request("PROPFIND", f"{flow.files}/{flow.dir}/d.txt", headers={"Depth": "0"})
    etag = re.search(r"<d:getetag>([^<]*)", r.text)[1]
    r = flow.alice.put(f"{flow.base}/remote.php/dav/systemtags-relations/files/"
                       f"{flow.id('d.txt')}/{tag}")
    assert r.status_code == 201, r.text
    r = flow.alice.request("PROPFIND", f"{flow.files}/{flow.dir}/d.txt", headers={"Depth": "0"})
    assert re.search(r"<d:getetag>([^<]*)", r.text)[1] == etag
    assert always not in flow.tags("d.txt")


def test_tag_condition(flow):
    """The tag of a folder counts for what is below it, and what a rule sees
    is the state before the change: a tag set by one rule does not count for
    another until the next one."""
    given = flow.tag()
    flow.dav("MKCOL", "one")
    flow.dav("MKCOL", "one/two")
    r = flow.alice.put(f"{flow.base}/remote.php/dav/systemtags-relations/files/"
                       f"{flow.id('one')}/{given}")
    assert r.status_code == 201, r.text
    first = flow.rule(("FileSystemTags", "is", given))
    second = flow.rule(("FileSystemTags", "is", first), ("FileName", "is", "a.txt"))
    without = flow.rule(("FileSystemTags", "!is", given))
    flow.put("one/two/a.txt")
    tags = flow.tagged("one/two/a.txt", first)
    assert first in tags and without not in tags and second not in tags
    flow.put("one/two/a.txt", b"again")
    assert second in flow.tagged("one/two/a.txt", second)
    flow.put("plain.txt")
    assert without in flow.tagged("plain.txt", without)


def test_several_and_hidden_tags(flow):
    tags = [flow.tag(), flow.tag(userVisible=False, userAssignable=False),
            flow.tag(userAssignable=False)]
    flow.rule(("FileName", "is", "a.txt"), tags=tags)
    flow.put("a.txt")
    # Restricted ones too; users do not see the invisible one.
    seen = flow.tagged("a.txt", tags[2])
    assert seen == {tags[0], tags[2]}
    # Without one of its tags a rule sets none.
    always = flow.rule(("FileName", "matches", "/./"))
    flow.admin.delete(f"{flow.base}/remote.php/dav/systemtags/{tags[0]}")
    flow.dav("MKCOL", "later")
    flow.put("later/a.txt")
    assert flow.tagged("later/a.txt", always) == {always}


def test_rules_on_enoikos_pages(target, flow):
    """Enoiko's own page keeps a user's own rules, where tags go by name and
    are made when they do not exist. They count only for that user's changes,
    and nobody reaches another's rule through it."""
    if target.get("target") != "enoiko":
        pytest.skip("Enoiko's own pages")

    def login(uid):
        cred = target["users"][uid]
        r = requests.post(f"{flow.base}/api/auth/login",
                          json={"username": cred["login"], "password": cred["password"]})
        assert r.status_code == 200, r.text
        return {"Authorization": f"Bearer {r.json()['access_token']}"}

    alice, bob, admin = login("Alice"), login("bob"), login("admin")
    own = f"{flow.base}/api/tag-rules"
    everyone = f"{flow.base}/api/admin/nextcloud/tag-rules"
    name = f"flow-{uuid.uuid4().hex[:8]}"
    rule = {"name": "mine", "tags": [name],
            "checks": [{"kind": "FileName", "operator": "is", "value": "a.txt"}]}
    r = requests.post(own, headers=bob, json=rule)
    assert r.status_code == 201, r.text
    of_bob = r.json()
    assert of_bob == {**rule, "id": of_bob["id"], "active": True, "command": None, "events": []}
    r = requests.post(own, headers=alice, json={**rule, "tags": [name.upper(), f"{name}-2"]})
    assert r.status_code == 201, r.text
    of_alice = r.json()
    try:
        assert of_alice["tags"] == [name, f"{name}-2"]
        seen = requests.get(own, headers=alice).json()
        assert [x["id"] for x in seen["rules"]] == [of_alice["id"]]
        for call in (requests.put, requests.delete):
            r = call(f"{own}/{of_bob['id']}", headers=alice, json=rule)
            assert r.status_code == 403, r.text
        assert requests.get(everyone, headers=alice).status_code == 403
        assert "admin" in requests.get(everyone, headers=admin).json()["groups"]
        # Nothing is made for a rule that is refused.
        bad = {**rule, "tags": [f"{name}-3"],
               "checks": [{"kind": "FileSize", "operator": "less", "value": "much"}]}
        assert requests.post(own, headers=alice, json=bad).status_code == 400
        assert f"{name}-3" not in requests.get(own, headers=alice).json()["tags"]

        numbers = dict(zip(of_alice["tags"], next(
            x for x in flow.alice.get(f"{flow.api}/user").json()["ocs"]["data"][OPERATION]
            if x["id"] == of_alice["id"])["operation"].split(",")))
        flow.made += numbers.values()
        bobs = numbers[name]
        r = requests.put(f"{own}/{of_alice['id']}", headers=alice,
                         json={**rule, "tags": [f"{name}-2"]})
        assert r.status_code == 200, r.text
        flow.put("a.txt")
        tags = flow.tagged("a.txt", numbers[f"{name}-2"])
        assert numbers[f"{name}-2"] in tags and bobs not in tags
    finally:
        for who, made in ((bob, of_bob), (alice, of_alice)):
            assert requests.delete(f"{own}/{made['id']}", headers=who).status_code == 204
