"""Differential test: Enoiko must answer like Nextcloud 35.0.4.

See ``scenarios.py`` for what is sent and ``normalize.py`` for what is
compared. Golden answers live in ``golden/`` and are refreshed with
``run.sh --record`` against the reference container.
"""

from __future__ import annotations

import difflib
import json

import pytest

from conftest import golden_path
from normalize import project
from scenarios import ACCOUNTS, BY_ID, SCENARIOS


def _dump(data) -> str:
    return json.dumps(data, indent=2, sort_keys=True, ensure_ascii=False) + "\n"


@pytest.mark.parametrize("account", ACCOUNTS)
@pytest.mark.parametrize("scenario_id", [s.id for s in SCENARIOS])
def test_matches_nextcloud(scenario_id, account, runner_for, recording):
    scenario = BY_ID[scenario_id]
    actual = runner_for(account).run(scenario)
    path = golden_path(scenario_id, account)

    if recording:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(_dump({"scenario": scenario.title, "captures": actual}))
        return

    if not path.exists():
        pytest.fail(f"no golden answer at {path}; run `run.sh --record` against the reference")
    expected = json.loads(path.read_text())["captures"]
    projected, notes = project(expected, actual)
    for note in notes:
        print(f"tolerated: {note}")
    if projected != expected:
        diff = "".join(difflib.unified_diff(
            _dump(expected).splitlines(keepends=True),
            _dump(projected).splitlines(keepends=True),
            fromfile=f"nextcloud-35.0.4/{scenario_id}/{account}",
            tofile=f"enoiko/{scenario_id}/{account}",
        ))
        pytest.fail(f"{scenario.title}\n{diff}", pytrace=False)
