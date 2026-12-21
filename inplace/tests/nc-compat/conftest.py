"""pytest wiring for the differential suite.

Two modes, chosen by ``run.sh``:

* ``--record``: the target is the Nextcloud reference; every scenario's
  normalized answer is written to ``golden/<scenario>/<account>.json``.
* default: the target is Enoiko; every answer is compared with the golden
  file. A mismatch prints a unified diff of the normalized answers.

``--target-file`` is the JSON ``occ_shim.py seed`` wrote: base URL plus an
app password per account.
"""

from __future__ import annotations

import json
import re
import tomllib
from pathlib import Path

import pytest
import requests

HERE = Path(__file__).resolve().parent
GOLDEN = HERE / "golden"


def pytest_addoption(parser):
    parser.addoption("--target-file", required=True, help="seed output from occ_shim.py")
    parser.addoption("--record", action="store_true", help="write golden files instead of comparing")


@pytest.fixture(scope="session")
def target(request) -> dict:
    return json.loads(Path(request.config.getoption("--target-file")).read_text())


@pytest.fixture(scope="session")
def recording(request) -> bool:
    return request.config.getoption("--record")


def load_known_gaps() -> dict:
    path = HERE / "known_gaps.toml"
    return tomllib.loads(path.read_text()) if path.exists() else {}


def pytest_collection_modifyitems(config, items):
    """Known gaps are strict xfails: a gap that closes turns the run red.

    That is the ratchet — once Enoiko matches Nextcloud on a scenario the
    entry must be deleted from ``known_gaps.toml``, so it can never silently
    regress again. Recording mode ignores the list.
    """
    if config.getoption("--record"):
        return
    gaps = load_known_gaps()
    for item in items:
        params = item.callspec.params if hasattr(item, "callspec") else {}
        sid = params.get("scenario_id") or (f"litmus.{params['suite']}" if "suite" in params else None)
        acct = params.get("account")
        gap = gaps.get(sid)
        if gap and acct in gap.get("accounts", [acct]):
            item.add_marker(pytest.mark.xfail(reason=gap["reason"], strict=True))


class Runner:
    """Executes one scenario as one account and returns normalized captures."""

    def __init__(self, target: dict, account: str):
        self.base = target["base_url"]
        cred = target["users"][account]
        self.auth = (cred["login"], cred["app_password"])
        self.vars = {"user": cred["login"], "base": self.base}
        self.http = requests.Session()

    def fill(self, s: str) -> str:
        return re.sub(r"\{(\w+)\}", lambda m: str(self.vars.get(m.group(1), m.group(0))), s)

    def run(self, scenario) -> list[dict]:
        from normalize import json_shape, multistatus, norm_header, pick

        captured = []
        for i, step in enumerate(scenario.steps):
            headers = {k: self.fill(v) for k, v in step.headers.items()}
            body = step.body.encode() if isinstance(step.body, str) else step.body
            resp = self.http.request(
                step.method, self.base + self.fill(step.path), data=body, headers=headers,
                auth=self.auth if step.auth else None, allow_redirects=False, timeout=60,
            )
            for name, source in step.save.items():
                kind, key = source.split(":", 1)
                value = resp.headers.get(key, "") if kind == "header" else ""
                self.vars[name] = value
                # Nextcloud's OC-FileId is "<zero-padded id><instance id>";
                # the versions endpoint takes the bare number.
                digits = re.match(r"0*(\d+)", value)
                self.vars[f"{name}_num"] = digits.group(1) if digits else value
            if not step.capture:
                continue

            entry: dict = {"step": i, "request": f"{step.method} {step.path}", "status": resp.status_code}
            if step.compare_headers:
                entry["headers"] = {
                    h: norm_header(h, resp.headers.get(h), self.base) for h in step.compare_headers
                }
            entry["body"] = self._body(step, resp, json_shape, multistatus, pick)
            captured.append(entry)
        return captured

    @staticmethod
    def _body(step, resp, json_shape, multistatus, pick):
        if step.kind == "multistatus":
            if resp.status_code != 207:
                return f"<not multistatus: {resp.headers.get('Content-Type', '?').split(';')[0]}>"
            try:
                return multistatus(resp.content)
            except Exception as e:  # noqa: BLE001 — a parse failure IS the finding
                return f"<unparseable XML: {e}>"
        if step.kind == "json":
            try:
                data = resp.json()
            except ValueError:
                return f"<not JSON: {resp.headers.get('Content-Type', '?').split(';')[0]}>"
            out = {"shape": json_shape(data)}
            if step.exact_paths:
                out["exact"] = {p: pick(data, p) for p in step.exact_paths}
            return out
        return None


@pytest.fixture
def runner_for(target):
    return lambda account: Runner(target, account)


def golden_path(scenario_id: str, account: str) -> Path:
    return GOLDEN / scenario_id / f"{account}.json"
