"""Federated sharing, step 1: the server's federation identity
(decision ``nc-federation.md``).

Both targets publish OCM discovery with a public key whose ``keyId`` lives
on the server itself, and the ``webdav`` protocol at
``/public.php/webdav/``. What a switched-off direction answers is pinned
in ``src/inplace/federation/mod.rs``.
"""

from __future__ import annotations

import requests


def test_discovery(target):
    base = target["base_url"]
    for path in ("/.well-known/ocm", "/ocm-provider"):
        r = requests.get(base + path)
        assert r.status_code == 200, path
        d = r.json()
        assert d["enabled"] is True
        assert d["apiVersion"] == "1.0-proposal1"
        assert d["endPoint"].endswith("/ocm")
        assert d["publicKey"]["keyId"].endswith("/ocm#signature")
        assert d["publicKey"]["publicKeyPem"].startswith("-----BEGIN PUBLIC KEY-----")
        assert d["provider"].startswith("Nextcloud 35.0.4")
        rt = d["resourceTypes"][0]
        assert rt["name"] == "file" and rt["protocols"]["webdav"] == "/public.php/webdav/"
        assert {"notifications", "shares"} <= set(d["capabilities"])
    # One key per instance: both addresses publish the same one.
    a = requests.get(base + "/.well-known/ocm").json()["publicKey"]
    b = requests.get(base + "/ocm-provider").json()["publicKey"]
    assert a == b
