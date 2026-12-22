"""litmus (RFC 4918) on Nextcloud's paths, scored against Nextcloud itself.

Upstream's `tests/webdav/run-litmus.sh` runs litmus against Enoiko's own
`/webdav/` tree. Clients configured for Nextcloud never touch that tree;
they use `/remote.php/dav/files/<uid>/`, which is a different handler. This
suite runs the same litmus suites there.

Nextcloud 35.0.4 itself fails a handful of litmus tests (shared-lock and
conditional-PUT corner cases). Those are recorded in ``golden/litmus/`` and
the rule is *at least as good as the reference*: a test Nextcloud passes
must pass on Enoiko; a test Nextcloud fails may pass. Clients are tuned to
Nextcloud's behaviour, so where Enoiko is stricter the difference is listed
in the output, but it does not fail the run.

Skipped when ``litmus`` is not installed.
"""

from __future__ import annotations

import json
import re
import shutil
import subprocess
from pathlib import Path

import pytest
import requests

from conftest import GOLDEN

SUITES = ["basic", "copymove", "props", "locks", "http"]
ACCOUNT = "bob"

pytestmark = pytest.mark.skipif(shutil.which("litmus") is None, reason="litmus not installed")

_TEST = re.compile(r"(?m)^\s*(\d+)\. (\w+)\.*")


def parse(output: str) -> dict[str, str]:
    """`N. name..... pass|FAIL|SKIPPED` → {"NN.name": result}."""
    results: dict[str, str] = {}
    marks = list(_TEST.finditer(output))
    for i, m in enumerate(marks):
        key = f"{int(m.group(1)):02d}.{m.group(2)}"
        seg = output[m.end(): marks[i + 1].start() if i + 1 < len(marks) else len(output)]
        if "FAIL" in seg:
            res = "FAIL"
        elif "SKIPPED" in seg:
            res = "SKIPPED"
        elif "pass" in seg:
            res = "pass"
        else:
            continue  # the duplicate echo litmus prints before the result
        results[key] = res
    return results


@pytest.mark.parametrize("suite", SUITES)
def test_litmus(suite, target, recording, tmp_path):
    base = target["base_url"]
    cred = target["users"][ACCOUNT]
    auth = (cred["login"], cred["app_password"])
    url = f"{base}/remote.php/dav/files/{cred['login']}/litmus-{suite}/"
    requests.request("DELETE", url, auth=auth, timeout=30)
    requests.request("MKCOL", url, auth=auth, timeout=30)

    proc = subprocess.run(
        ["litmus", url, auth[0], auth[1]], capture_output=True, text=True, timeout=600,
        cwd=tmp_path, env={"TESTS": suite, "PATH": "/usr/bin:/bin:/usr/local/bin"},
    )
    # Kept beside the server log: CI prints it, because an xfailed suite
    # otherwise hides which litmus tests failed and why.
    work = Path(__file__).parent / ".work"
    work.mkdir(exist_ok=True)
    (work / f"litmus-{suite}.out").write_text(proc.stdout + proc.stderr)
    actual = parse(proc.stdout + proc.stderr)
    assert actual, f"no litmus results parsed:\n{proc.stdout[-2000:]}"

    path = GOLDEN / "litmus" / f"{suite}.json"
    if recording:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(actual, indent=2, sort_keys=True) + "\n")
        return

    expected = json.loads(path.read_text())
    worse = {k: (v, actual.get(k, "missing")) for k, v in expected.items()
             if v == "pass" and actual.get(k) != "pass"}
    better = sorted(k for k, v in expected.items() if v != "pass" and actual.get(k) == "pass")
    if better:
        print(f"litmus/{suite}: passes where Nextcloud fails: {', '.join(better)}")
    assert not worse, (
        f"litmus/{suite} fails where Nextcloud 35.0.4 passes "
        f"(test: nextcloud → enoiko): {json.dumps(worse, indent=1)}\n"
        f"debug log: {tmp_path / 'debug.log'}"
    )
