"""status.php carries every key Nextcloud answers, with its type.

``core.status`` stays xfail on ``productname`` (an open question), so the
other keys are pinned here. Regression it caught: ``extendedSupport`` was
missing, and clients that deserialise status.php into a typed model need
the boolean.
"""

from __future__ import annotations

import requests


def test_status_keys(target):
    body = requests.get(f"{target['base_url']}/status.php").json()
    assert body["extendedSupport"] is False
    for key in ("installed", "maintenance", "needsDbUpgrade"):
        assert isinstance(body[key], bool), key
    for key in ("version", "versionstring", "edition", "productname"):
        assert isinstance(body[key], str), key


def test_the_version_is_the_one_replaced(target):
    """The clients enable features by the server's version, and the
    diff masks it. Regression it caught: the fork answered upstream's
    emulated 28.0.4, so the apps treated it as a three-year-older server.
    """
    assert requests.get(f"{target['base_url']}/status.php").json()["versionstring"] == "35.0.4"
    r = requests.get(f"{target['base_url']}/ocs/v2.php/cloud/capabilities",
                     params={"format": "json"}, headers={"OCS-APIRequest": "true"})
    v = r.json()["ocs"]["data"]["version"]
    assert (v["major"], v["minor"], v["micro"], v["string"]) == (35, 0, 4, "35.0.4")
