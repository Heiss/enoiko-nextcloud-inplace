"""Capabilities advertise the Notes and share APIs the layer serves.

Regression it caught: upstream answered ``files_sharing.api_enabled:
false`` and had no ``notes`` block, so the share sheet stayed hidden in
every client and the Notes apps reported the Notes app as missing, even
with both APIs implemented.
"""

from __future__ import annotations

import requests


def test_notes_and_sharing_are_advertised(target):
    r = requests.get(f"{target['base_url']}/ocs/v2.php/cloud/capabilities",
                     params={"format": "json"}, headers={"OCS-APIRequest": "true"})
    caps = r.json()["ocs"]["data"]["capabilities"]
    assert "1.3" in caps["notes"]["api_version"]
    assert caps["notes"]["notes_path"] == "Notes"
    assert caps["files_sharing"]["api_enabled"] is True
    assert caps["files_sharing"]["public"]["enabled"] is True
    # Shares with groups are made over the share API (test_share_mounts.py).
    assert caps["files_sharing"]["group"]["enabled"] is True
    # Federation follows Nextcloud's switches (decision nc-federation.md);
    # the suite runs the directions being built, so both are booleans.
    fed = caps["files_sharing"]["federation"]
    assert isinstance(fed["outgoing"], bool) and isinstance(fed["incoming"], bool)
