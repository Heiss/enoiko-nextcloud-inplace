"""The sentences the server words itself: activities, dashboard, statuses.

Gap it closes: they were English whatever the account's language, so a
German phone turned half English with the move. The table the layer reads
(`src/inplace/phrases.json`) is checked on the reference, too: what it says
is what Nextcloud answers.
"""

from __future__ import annotations

import json
import time
from pathlib import Path

import pytest
import requests

UID = "Alice"
TABLE = json.loads((Path(__file__).parents[3] / "src/inplace/phrases.json").read_text())["phrases"]
LANGUAGES = sorted({language for by in TABLE.values() for language in by})


def say(language, english):
    return TABLE.get(english, {}).get(language, english)


@pytest.fixture
def alice(target):
    cred = target["users"][UID]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    s.headers["OCS-APIRequest"] = "true"
    s.base = target["base_url"]
    return s


def ocs(s, path, language):
    r = s.get(f"{s.base}/ocs/v2.php/apps/{path}", params={"format": "json"},
              headers={"Accept-Language": language.replace("_", "-")})
    assert r.status_code == 200, (path, language, r.text[:200])
    return r.json()["ocs"]["data"]


@pytest.mark.parametrize("path, words", [
    ("activity/api/v2/activity/filters",
     lambda d: {f["id"]: f["name"] for f in d}),
    ("user_status/api/v1/predefined_statuses",
     lambda d: {p["id"]: p["message"] for p in d}),
    ("dashboard/api/v1/widgets",
     lambda d: {(w, i): t for w in ("activity", "calendar", "files-favorites", "notes", "user_status",
                          "recommendations")
                for i, t in enumerate([d[w]["title"], *(b["text"] for b in d[w].get("buttons") or [])])}),
])
def test_lists_are_translated(alice, path, words):
    english = words(ocs(alice, path, "en"))
    assert "Notes" in english.values() or len(english) > 5
    for language in LANGUAGES:
        assert words(ocs(alice, path, language)) == {
            k: say(language, v) for k, v in english.items()
        }, language


def test_what_empty_widgets_say_is_translated(alice):
    # Missed at first: the lists were translated, these lines were not.
    english = ocs(alice, "dashboard/api/v2/widget-items?widgets[]=calendar&widgets[]=files-favorites", "en")
    german = ocs(alice, "dashboard/api/v2/widget-items?widgets[]=calendar&widgets[]=files-favorites", "de")
    for widget, w in english.items():
        for line in ("emptyContentMessage", "halfEmptyContentMessage"):
            assert german[widget][line] == say("de", w[line]), widget
    said = [w[line] for w in german.values() for line in ("emptyContentMessage", "halfEmptyContentMessage")]
    assert {"Keine Favoriten", "Keine anstehenden Termine", "Heute keine weiteren Termine"} & set(said)


def test_activities_are_translated(alice):
    dav = f"{alice.base}/remote.php/dav/files/{UID}"
    assert alice.put(f"{dav}/spoken.txt", data=b"x").status_code in (201, 204)
    try:
        for _ in range(40):
            first = [a for a in ocs(alice, "activity/api/v2/activity", "de")
                     if a["object_name"] == "/spoken.txt"]
            if first:
                break
            time.sleep(0.5)
        assert first[0]["subject_rich"][0] in ("Du hast {file} erstellt", "Du hast {file} geändert")
        assert first[0]["subject"] == first[0]["subject_rich"][0].replace("{file}", "spoken.txt")
        assert first[0]["subject_rich"][1]["file"]["name"] == "spoken.txt"
    finally:
        alice.delete(f"{dav}/spoken.txt")
