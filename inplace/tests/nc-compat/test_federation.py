"""Federated sharing, step 1: the server's federation identity
(decision ``nc-federation.md``).

Both targets publish OCM discovery with a public key whose ``keyId`` lives
on the server itself, and the ``webdav`` protocol at
``/public.php/webdav/``. On Enoiko both directions are still off, so a
share from another server is refused exactly as the reference refuses it
with incoming shares switched off (measured with
``occ config:app:set files_sharing incoming_server2server_share_enabled
--value=no``).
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


def test_switched_off_directions_refuse_as_nextcloud_does(target):
    if target.get("target") != "enoiko":
        return  # the reference has both on; measured with them off, see above
    base = target["base_url"]
    r = requests.post(base + "/ocm/shares", json={"shareWith": "x"})
    assert r.status_code == 503
    assert r.json() == {"message": "Server does not support federated cloud sharing"}
    r = requests.post(base + "/ocm/notifications", json={"notificationType": "SHARE_UNSHARED"})
    assert r.status_code == 501
    assert r.json() == {
        "message": 'Action "incoming shares disabled!" not supported or implemented.'
    }
    u = target["users"]["Alice"]
    caps = requests.get(
        base + "/ocs/v2.php/cloud/capabilities?format=json",
        auth=(u["login"], u["app_password"]),
        headers={"OCS-APIRequest": "true"},
    ).json()["ocs"]["data"]["capabilities"]
    fed = caps["files_sharing"]["federation"]
    assert fed["incoming"] is False and fed["outgoing"] is False
