"""Rules that run a command: ``workflow_script`` 6.1.0.

An administrator has files handed to a script when something happens to
them. Regression it would catch: Enoiko refused such rules, so scripts an
installation relies on (OCR, scans, exports) would silently stop at the move
(decision ``nc-flow-scripts.md``). Pins the events, the placeholders and
their quoting, and the refusals. Runs against the reference too, whose
behaviour it was written from.

Nextcloud runs commands from its background jobs, so there the test runs
those; Enoiko runs them a moment later by itself (``run.sh`` allows them with
``ENOIKO_NEXTCLOUD_FLOW_SCRIPTS=true``).
"""

from __future__ import annotations

import os
import subprocess
import time
import uuid
from pathlib import Path

import pytest

from test_flow import ENTITY, Flow, _checks, _message, _session

SCRIPT = "OCA\\WorkflowScript\\Operation"
CREATED, WRITTEN, RENAMED, DELETED, COPIED = (
    f"\\OCP\\Files::post{e}" for e in ("Create", "Write", "Rename", "Delete", "Copy"))
TAGGED = "OCP\\SystemTag\\ISystemTagObjectMapper::assignTags"
CONTAINER = os.environ.get("NC_REF_CONTAINER", "nc-compat-ref")


class Scripts(Flow):
    def __init__(self, target):
        super().__init__(target)
        self.reference = target.get("target") != "enoiko"
        # Every command appends a line to it.
        self.log = f"/tmp/flow-{uuid.uuid4().hex}"
        self.owner = target["users"]["Alice"].get("uid", "Alice")

    def body(self, command, events, *checks):
        checks = checks or (("FileName", "matches", "/^s/"),)
        return {"class": SCRIPT, "name": "", "checks": _checks(*checks),
                "operation": command, "entity": ENTITY, "events": list(events)}

    def script(self, command, events, *checks):
        r = self.keeper.post(f"{self.api}/global",
                             json=self.body(f"{command} >> {self.log}", events, *checks))
        assert r.status_code == 200, r.text
        self.rules.append(r.json()["ocs"]["data"]["id"])
        return r.json()["ocs"]["data"]

    def _read(self):
        if not self.reference:
            path = Path(self.log)
            return path.read_text() if path.exists() else ""
        docker = ["docker", "exec", "-u", "www-data", CONTAINER]
        subprocess.run([*docker, "php", "occ", "background-job:worker", "--stop_after=2s", "-i", "1",
                        "OCA\\WorkflowScript\\BackgroundJobs\\Launcher"],
                       check=True, capture_output=True)
        return subprocess.run([*docker, "cat", self.log], capture_output=True, text=True).stdout

    def lines(self, count):
        """The new lines, once there are ``count``. Commands run side by
        side, so in no order. Waits on for some that should not come."""
        end = time.monotonic() + 15
        while True:
            lines = self._read().splitlines()[self.seen:]
            if len(lines) >= count or time.monotonic() > end:
                break
            time.sleep(0.1)
        if not self.reference:
            time.sleep(0.3)
            lines = self._read().splitlines()[self.seen:]
        self.seen += len(lines)
        return sorted(lines)

    seen = 0

    def close(self):
        super().close()
        if self.reference:
            subprocess.run(["docker", "exec", "-u", "www-data", CONTAINER, "rm", "-f", self.log])
        else:
            Path(self.log).unlink(missing_ok=True)


@pytest.fixture
def scripts(target):
    s = Scripts(target)
    yield s
    s.close()


def test_api(scripts):
    made = scripts.script("echo %n", [CREATED, WRITTEN])
    assert made["class"] == SCRIPT and made["operation"] == f"echo %n >> {scripts.log}"
    assert made["events"] == [CREATED, WRITTEN]
    listed = scripts.admin.get(f"{scripts.api}/global").json()["ocs"]["data"]
    assert made["id"] in [r["id"] for r in listed[SCRIPT]]
    of_class = scripts.admin.get(f"{scripts.api}/global/{SCRIPT}").json()["ocs"]["data"]
    assert made["id"] in [r["id"] for r in of_class]

    for body, message in [
        (scripts.body("", [CREATED]), "Please provide a script name"),
        (scripts.body("true", []), "No events are chosen."),
        (scripts.body("true", ["nope"]), f"Entity {ENTITY} has no event nope"),
        (scripts.body("x" * 5000, [CREATED]), "The provided operation data is too long"),
        (scripts.body("  ", [CREATED]), "The script does not seem to be executable"),
        (scripts.body("true\ntrue", [CREATED]), "The script does not seem to be executable"),
    ]:
        r = scripts.keeper.post(f"{scripts.api}/global", json=body)
        assert (r.status_code, _message(r)) == (400, message)


def test_events_and_placeholders(scripts, target):
    scripts.script("echo %e %a %o %n [%x] $(cat %f | head -c 9)",
                   [CREATED, WRITTEN, RENAMED, COPIED])
    here = f"Alice/files/{scripts.dir}"
    who = "Alice Alice"
    scripts.put("s a.txt")
    assert scripts.lines(2) == [f"{CREATED} {who} {here}/s a.txt [] hello",
                                f"{WRITTEN} {who} {here}/s a.txt [] hello"]
    scripts.put("s a.txt", b"new data")
    assert scripts.lines(1) == [f"{WRITTEN} {who} {here}/s a.txt [] new data"]
    # What a name holds stays text: quotes, a variable, another placeholder.
    odd = "s'b$HOME;%a.txt"
    scripts.dav("MOVE", "s a.txt", to="s'b$HOME;%25a.txt")
    assert scripts.lines(1) == [f"{RENAMED} {who} {here}/{odd} [/{here}/s a.txt] new data"]
    # Moved and renamed at once is one event.
    scripts.dav("MKCOL", "to")
    scripts.put("s1.txt")
    scripts.lines(2)
    scripts.dav("MOVE", "s1.txt", to="to/s2.txt")
    assert scripts.lines(1) == [f"{RENAMED} {who} {here}/to/s2.txt [/{here}/s1.txt] hello"]
    scripts.dav("COPY", "s'b$HOME;%25a.txt", to="sc.txt")
    assert scripts.lines(3) == [f"{COPIED} {who} {here}/sc.txt [/{here}/{odd}] new data",
                                f"{CREATED} {who} {here}/sc.txt [] new data",
                                f"{WRITTEN} {who} {here}/sc.txt [] new data"]
    # Names that would run in a line with quotes around the placeholder.
    scripts.put("s$(id).txt")
    scripts.put("s`id`.txt")
    scripts.dav("MKCOL", "sdir")
    scripts.put("plain.txt")
    assert scripts.lines(0) == []


def test_who_did_it_and_whose_it_is(scripts, target):
    scripts.script("echo %a %o %n", [CREATED])
    bob = _session(target, "bob")
    shares = f"{scripts.base}/ocs/v2.php/apps/files_sharing/api/v1/shares"
    r = scripts.alice.post(shares, data={"path": f"/{scripts.dir}", "shareType": 0,
                                         "shareWith": bob.auth[0], "permissions": 31})
    assert r.status_code == 200, r.text
    url = f"{scripts.base}/remote.php/dav/files/{bob.auth[0]}/{scripts.dir}/s.txt"
    assert bob.put(url, data=b"b").status_code == 201
    assert scripts.lines(1) == [f"bob Alice Alice/files/{scripts.dir}/s.txt"]


def test_deleted_and_tagged(scripts):
    scripts.dav("MKCOL", "sdir")
    scripts.put("sdir/s.txt")
    scripts.put("s2.txt")
    ids = {p: scripts.id(p) for p in ("sdir", "s2.txt")}
    scripts.script("echo %e %i", [DELETED, TAGGED])
    tag = scripts.tag()
    r = scripts.alice.put(f"{scripts.base}/remote.php/dav/systemtags-relations/files/"
                          f"{ids['s2.txt']}/{tag}")
    assert r.status_code == 201, r.text
    assert scripts.lines(1) == [f"{TAGGED} {ids['s2.txt']}"]
    # A folder is one event, not one for each thing in it.
    scripts.dav("DELETE", "sdir")
    scripts.dav("DELETE", "s2.txt")
    assert scripts.lines(2) == sorted(f"{DELETED} {i}" for i in ids.values())
    # Tags set by a rule count, together once.
    scripts.rule(("FileName", "is", "s3.txt"), tags=[scripts.tag(), scripts.tag()])
    scripts.put("s3.txt")
    assert scripts.lines(1) == [f"{TAGGED} {scripts.id('s3.txt')}"]


def test_the_servers_secrets_stay_its_own(scripts):
    """A command must not see the server's environment: it holds the
    database's address and the key that signs sessions."""
    if scripts.reference:
        pytest.skip("Enoiko's own guard")
    scripts.script("env | sed 's/=.*//' | sort | tr '\\n' ' '", [CREATED])
    scripts.put("s4.txt")
    names = " ".join(scripts.lines(1))
    assert "PATH" in names and "OXICLOUD" not in names and "ENOIKO" not in names
