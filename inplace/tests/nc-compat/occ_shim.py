#!/usr/bin/env python3
"""A stand-in for Nextcloud's `occ` — the subset the compatibility suites need.

Nextcloud's own integration suites (Behat, `build/integration/`) and the
reference instance both create their fixtures through `occ`. Enoiko has no
`occ`, so this shim speaks the same commands to either side:

* ``--target nextcloud`` runs the real `occ` inside the reference container
  (``docker exec -u www-data <container> php occ …``);
* ``--target enoiko`` maps the command onto Enoiko's REST admin API.

Only what a suite actually calls is implemented. An unknown command exits 2
with a message naming it, so a new Behat step that needs one more command
fails loudly instead of being silently skipped.

The ``seed`` command is what the differential suite uses: it creates every
account in ``fixtures/users.json`` and an app password for each, and writes
``{base_url, users: {uid: {login, app_password, stored_uid}}}`` — the
credentials a client configured against Nextcloud would send.

Standard library only, so it runs before any venv exists.
"""

from __future__ import annotations

import argparse
import base64
import json
import os
import re
import shlex
import subprocess
import sys
import urllib.error
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
STATE_DIR = HERE / ".work"


class OccError(Exception):
    pass


# ── HTTP helper (stdlib only) ────────────────────────────────────────────────


def http(method: str, url: str, *, json_body=None, headers=None, basic=None):
    data = None
    hdrs = {"Accept": "application/json", "OCS-APIRequest": "true"}
    if headers:
        hdrs.update(headers)
    if json_body is not None:
        data = json.dumps(json_body).encode()
        hdrs["Content-Type"] = "application/json"
    if basic:
        token = base64.b64encode(f"{basic[0]}:{basic[1]}".encode()).decode()
        hdrs["Authorization"] = f"Basic {token}"
    req = urllib.request.Request(url, data=data, method=method, headers=hdrs)
    try:
        with urllib.request.urlopen(req, timeout=30) as resp:
            body = resp.read()
            return resp.status, body
    except urllib.error.HTTPError as e:
        return e.code, e.read()


# ── Nextcloud backend: the real occ ──────────────────────────────────────────


class NextcloudOcc:
    def __init__(self, base_url: str, container: str):
        self.base_url = base_url.rstrip("/")
        self.container = container

    def occ(self, *args: str, env: dict[str, str] | None = None) -> str:
        cmd = ["docker", "exec", "-u", "www-data"]
        for k, v in (env or {}).items():
            cmd += ["-e", f"{k}={v}"]
        cmd += [self.container, "php", "occ", "--no-interaction", *args]
        res = subprocess.run(cmd, capture_output=True, text=True)
        if res.returncode != 0:
            raise OccError(f"occ {' '.join(args)} failed: {res.stdout}{res.stderr}")
        return res.stdout

    def user_exists(self, uid: str) -> bool:
        res = subprocess.run(
            ["docker", "exec", "-u", "www-data", self.container, "php", "occ", "user:info", uid],
            capture_output=True,
            text=True,
        )
        return res.returncode == 0

    def user_add(self, uid, password, display_name=None, email=None, admin=False):
        if not self.user_exists(uid):
            args = ["user:add", "--password-from-env"]
            if display_name:
                args.append(f"--display-name={display_name}")
            if admin:
                args.append("--group=admin")
            args.append(uid)
            self.occ(*args, env={"OC_PASS": password})
        else:
            self.occ("user:resetpassword", "--password-from-env", uid, env={"OC_PASS": password})
        if email:
            self.occ("user:setting", uid, "settings", "email", email)
        # Nextcloud creates the default calendar and address book on the
        # account's FIRST LOGIN, not at creation. A client never sees an
        # account that has not logged in once, so do it here.
        http("GET", f"{self.base_url}/ocs/v2.php/cloud/user?format=json", basic=(uid, password))
        return uid

    def auth_token_add(self, uid, password) -> str:
        out = self.occ("user:auth-tokens:add", "--name=nc-compat", "--password-from-env", uid,
                       env={"OC_PASS": password})
        tokens = re.findall(r"^[A-Za-z0-9]{20,}$", out, re.M)
        if not tokens:
            raise OccError(f"no app password in occ output: {out!r}")
        # An app password minted by occ posts "An administrator created an
        # app password" into the account. A client's own login flow does
        # not, so clear it: the notifications scenario compares the API,
        # not this fixture's side effect.
        http("DELETE", f"{self.base_url}/ocs/v2.php/apps/notifications/api/v2/notifications",
             basic=(uid, tokens[-1]))
        return tokens[-1]

    def user_delete(self, uid):
        if self.user_exists(uid):
            self.occ("user:delete", uid)


# ── Enoiko backend: REST admin API ───────────────────────────────────────────


class EnoikoOcc:
    """Maps occ commands onto `/api/setup`, `/api/admin/users`, app passwords.

    The first admin in the fixtures becomes the instance owner through
    `/api/setup`; everyone else is created by that owner. Passwords are kept
    in a small state file because `user:auth-tokens:add` on Enoiko must log
    in as the user — Nextcloud's occ can mint a token without one.
    """

    def __init__(self, base_url: str, admin_uid: str, admin_password: str):
        self.base_url = base_url.rstrip("/")
        self.admin = (admin_uid, admin_password)
        self.state_file = STATE_DIR / "enoiko-occ-state.json"
        self._owner_token: str | None = None

    def _state(self) -> dict:
        if self.state_file.exists():
            return json.loads(self.state_file.read_text())
        return {}

    def _save_state(self, state: dict):
        STATE_DIR.mkdir(exist_ok=True)
        self.state_file.write_text(json.dumps(state, indent=2))

    def _login(self, uid: str, password: str) -> dict:
        status, body = http("POST", f"{self.base_url}/api/auth/login",
                            json_body={"username": uid, "password": password})
        if status != 200:
            raise OccError(f"login {uid} → {status}: {body[:300]!r}")
        return json.loads(body)

    def _owner(self) -> str:
        if self._owner_token:
            return self._owner_token
        uid, pw = self.admin
        status, body = http("POST", f"{self.base_url}/api/setup",
                            json_body={"username": uid, "password": pw, "email": f"{uid}@example.com"})
        if status not in (201, 403):
            raise OccError(f"/api/setup → {status}: {body[:300]!r}")
        self._owner_token = self._login(uid, pw)["access_token"]
        return self._owner_token

    def user_add(self, uid, password, display_name=None, email=None, admin=False):
        state = self._state()
        if (uid, password) == self.admin:
            self._owner()
            stored = self._login(uid, password)["user"]["full"]["user"].get("username", uid)
        else:
            status, body = http(
                "POST", f"{self.base_url}/api/admin/users",
                headers={"Authorization": f"Bearer {self._owner()}"},
                json_body={"username": uid, "password": password,
                           "email": email or f"{uid.lower()}@example.com",
                           "role": "admin" if admin else "user"},
            )
            if status == 201:
                stored = json.loads(body)["user"].get("username", uid)
            elif status == 409:
                stored = self._login(uid, password)["user"]["full"]["user"].get("username", uid)
            else:
                raise OccError(f"create {uid} → {status}: {body[:300]!r}")
        if stored != uid:
            self._record_nc_uid(uid, stored)
        if display_name:
            self._record_display_name(stored, display_name)
        state[uid] = {"password": password, "stored_uid": stored}
        self._save_state(state)
        return stored

    def _record_nc_uid(self, uid: str, username: str):
        """Keep the uid's case, as the Nextcloud importer does for a migrated
        account (`inplace.nc_uids`, src/inplace/nc_uid.rs). Enoiko has no API
        for it: the importer is its only writer, so the shim writes the row
        through `psql` (`$NC_COMPAT_PSQL`, set by run.sh)."""
        sql = ("INSERT INTO inplace.nc_uids (user_id, nc_uid) "
               "SELECT id, :'uid' FROM auth.users WHERE username = :'username' "
               "ON CONFLICT (user_id) DO UPDATE SET nc_uid = EXCLUDED.nc_uid "
               "RETURNING user_id;")
        self._psql(sql, f"uid {uid!r}", uid=uid, username=username)

    def _record_display_name(self, username: str, display_name: str):
        """The display name, as the importer keeps it (`inplace.nc_profiles`,
        src/inplace/nc_profile.rs); Enoiko itself has none."""
        sql = ("INSERT INTO inplace.nc_profiles (user_id, display_name) "
               "SELECT id, :'display' FROM auth.users WHERE username = :'username' "
               "ON CONFLICT (user_id) DO UPDATE SET display_name = EXCLUDED.display_name "
               "RETURNING user_id;")
        self._psql(sql, f"display name of {username!r}",
                   display=display_name, username=username)

    def _psql(self, sql: str, what: str, **variables):
        cmd = os.environ.get("NC_COMPAT_PSQL")
        if not cmd:
            raise OccError(f"recording {what} needs NC_COMPAT_PSQL")
        args = [*shlex.split(cmd), "-v", "ON_ERROR_STOP=1", "-qtA"]
        for k, v in variables.items():
            args += ["-v", f"{k}={v}"]
        r = subprocess.run(args, input=sql, capture_output=True, text=True)
        if r.returncode != 0 or not r.stdout.strip():
            raise OccError(f"recording {what} → {r.returncode}: {r.stderr.strip() or 'no such user'}")

    def auth_token_add(self, uid, password=None) -> str:
        password = password or self._state().get(uid, {}).get("password")
        if not password:
            raise OccError(f"no password known for {uid}; run user:add first")
        token = self._login(uid, password)["access_token"]
        status, body = http("POST", f"{self.base_url}/api/auth/app-passwords",
                            headers={"Authorization": f"Bearer {token}"},
                            # What a Nextcloud token can do: files, calendars,
                            # contacts and creating shares (decision
                            # nc-app-password-sharing.md).
                            json_body={"label": "nc-compat",
                                       "scopes": "enoiko:files:rw,enoiko:calendar:rw,"
                                                 "enoiko:contacts:rw,enoiko:sharing:rw"})
        if status not in (200, 201):
            raise OccError(f"app password {uid} → {status}: {body[:300]!r}")
        return json.loads(body)["password"]

    def user_delete(self, uid):
        raise OccError("user:delete is not mapped for enoiko yet")


# ── CLI ──────────────────────────────────────────────────────────────────────


def load_fixtures() -> list[dict]:
    return json.loads((HERE / "fixtures" / "users.json").read_text())["users"]


def make_backend(args):
    users = load_fixtures()
    admin = next(u for u in users if u.get("admin"))
    if args.target == "nextcloud":
        return NextcloudOcc(args.base_url, args.container)
    return EnoikoOcc(args.base_url, admin["uid"], admin["password"])


def cmd_seed(backend, args):
    out = {"target": args.target, "base_url": args.base_url.rstrip("/"), "users": {}}
    for u in load_fixtures():
        stored = backend.user_add(u["uid"], u["password"], u.get("display_name"),
                                  u.get("email"), u.get("admin", False))
        app_pw = backend.auth_token_add(u["uid"], u["password"])
        # `login` is what a client configured against Nextcloud sends: the
        # uid exactly as Nextcloud spelled it. `stored_uid` is what the
        # server under test kept — they differ when a server case-folds.
        out["users"][u["uid"]] = {"login": u["uid"], "app_password": app_pw,
                                  "password": u["password"], "stored_uid": stored}
    dest = Path(args.out)
    dest.parent.mkdir(parents=True, exist_ok=True)
    dest.write_text(json.dumps(out, indent=2))
    print(f"seeded {len(out['users'])} accounts on {args.target} → {dest}")


def main(argv=None) -> int:
    p = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    p.add_argument("--target", choices=["nextcloud", "enoiko"], required=True)
    p.add_argument("--base-url", required=True)
    p.add_argument("--container", default=os.environ.get("NC_REF_CONTAINER", "nc-compat-ref"))
    p.add_argument("command")
    p.add_argument("rest", nargs=argparse.REMAINDER)
    args = p.parse_args(argv)
    backend = make_backend(args)

    try:
        if args.command == "seed":
            sp = argparse.ArgumentParser(prog="seed")
            sp.add_argument("--out", required=True)
            args.out = sp.parse_args(args.rest).out
            cmd_seed(backend, args)
        elif args.command == "user:add":
            sp = argparse.ArgumentParser(prog="user:add")
            sp.add_argument("--password-from-env", action="store_true")
            sp.add_argument("--display-name")
            sp.add_argument("--email")
            sp.add_argument("--group", action="append", default=[])
            sp.add_argument("uid")
            a = sp.parse_args(args.rest)
            pw = os.environ.get("OC_PASS") or os.environ.get("NC_PASS")
            if not pw:
                raise OccError("user:add needs --password-from-env with OC_PASS set")
            backend.user_add(a.uid, pw, a.display_name, a.email, "admin" in a.group)
            print(f'The account "{a.uid}" was created successfully')
        elif args.command in ("user:auth-tokens:add", "user:add-app-password"):
            sp = argparse.ArgumentParser(prog=args.command)
            sp.add_argument("--password-from-env", action="store_true")
            sp.add_argument("--name")
            sp.add_argument("uid")
            a = sp.parse_args(args.rest)
            pw = os.environ.get("OC_PASS") or os.environ.get("NC_PASS")
            print("app password:")
            print(backend.auth_token_add(a.uid, pw))
        elif args.command == "user:delete":
            backend.user_delete(args.rest[0])
            print("The specified user was deleted")
        else:
            print(f"occ_shim: command '{args.command}' is not implemented for {args.target}",
                  file=sys.stderr)
            return 2
    except OccError as e:
        print(f"occ_shim: {e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
