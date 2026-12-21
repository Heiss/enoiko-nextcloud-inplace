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
