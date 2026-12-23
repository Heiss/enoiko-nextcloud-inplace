"""Avatar addresses Nextcloud answers beside ``/index.php/avatar/<user>/<size>``
(decision ``nc-avatar-addresses.md``). Runs against the reference too.
"""

from __future__ import annotations

import requests


def test_avatar_addresses(target):
    """The dark variant and the addresses without ``index.php`` answer like
    the plain one. Regression it would catch: they were 404, so the apps in
    dark mode and the web client fell back to initials."""
    u = target["users"]["Alice"]
    s = requests.Session()
    s.auth = (u["login"], u["app_password"])
    for path in ("/index.php/avatar/{u}/64", "/index.php/avatar/{u}/64/dark",
                 "/avatar/{u}/64", "/avatar/{u}/64/dark"):
        r = s.get(target["base_url"] + path.format(u=u["login"]))
        assert r.status_code == 200, (path, r.status_code)
        assert r.headers["content-type"].startswith("image/"), (path, r.headers["content-type"])
