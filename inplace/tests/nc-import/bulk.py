#!/usr/bin/env python3
"""A large account: how long its import takes, how much memory it needs, and
that it goes on where it was when it is killed. At the end the server removes
the account again, by order of an administrator.

The account is generated, straight into the database and the data directory of
the prepared Nextcloud, and removed again at the end. The importer is killed
(SIGKILL, as by a power cut) once for every --kill-at, then runs to the end;
after that it brings the unchanged account up to date (`--replace`). Every
run prints its time and its peak memory.

    run.sh bulk --files 100000 --kill-at          # speed: one whole run

Standard library only.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import json
import os
import random
import re
import shutil
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from client import Client, q  # noqa: E402
from seed import FIXTURES, cal  # noqa: E402
from verify import CLI, FAILED, FROM, SOURCE, Server, check, same, sql  # noqa: E402

UID = "Bulk"
APP_PASSWORD = "bulk-app-password-of-the-generated-account-not-a-secret"
HOME = SOURCE / "data" / UID
T0 = 1_600_000_000
FOLDER = 50  # files in each
PARALLEL = 8  # contents the importer handles at a time (`files.rs`)
SUFFIXES = [(".txt", "text/plain"), (".jpg", "image/jpeg"), (".bin", "application/octet-stream"),
            (".md", "text/markdown")]


def nextcloud(statements: str) -> str:
    """Run SQL in Nextcloud's database."""
    client = {"mariadb": ["mariadb", "-unextcloud", "-pnextcloud", "-N", "nextcloud",
                          "--init-command=SET sql_mode='ANSI_QUOTES'"],
              "pgsql": ["psql", "-Unextcloud", "-v", "ON_ERROR_STOP=1", "-qtA", "nextcloud"]}
    engine = os.environ.get("NC_IMPORT_DB", "mariadb")
    r = subprocess.run(["docker", "exec", "-i", "nc-import-db", *client[engine]], input=statements,
                       capture_output=True, text=True)
    if r.returncode:
        raise SystemExit(f"Nextcloud database: {r.stderr[:2000]}")
    return r.stdout.strip()


def insert(table: str, columns: str, rows: list[tuple]):
    def value(v):
        return "NULL" if v is None else str(v) if isinstance(v, int) else "'" + v.replace("'", "''") + "'"
    out = []
    for i in range(0, len(rows), 1000):
        out.append(f"INSERT INTO {table} ({columns}) VALUES "
                   + ",".join("(" + ",".join(map(value, r)) + ")" for r in rows[i:i + 1000]) + ";")
    nextcloud("\n".join(out))


def content(i: int, version: int) -> bytes:
    """What file `i` holds; like in real accounts mostly small, some of it
    photos, one in twenty a copy of another file."""
    if i % 20 == 19:
        i -= 1
    r = random.Random(f"{i} {version}")
    noise = r.randbytes(min(int(r.lognormvariate(9, 1.5)), 4 << 20))
    if i % 4 == 1:
        return (FIXTURES / "exif-sample.jpg").read_bytes() + noise
    if i % 4 in (0, 3):
        return noise.hex().encode()
    return noise


class Account:
    def __init__(self, a: argparse.Namespace):
        self.files: dict[str, tuple[int, str]] = {}  # path → size, sha256
        self.versions = self.bytes = 0
        self.a = a

    def generate(self):
        a = self.a
        self.remove()
        mimes = dict(line.split() for line in nextcloud(
            "SELECT CONCAT(mimetype, ' ', id) FROM oc_mimetypes").splitlines())
        fileid = int(nextcloud("SELECT MAX(fileid) FROM oc_filecache"))
        nextcloud(f"""INSERT INTO oc_users (uid, displayname, password, uid_lower)
                SELECT '{UID}', '{UID}', password, '{UID.lower()}' FROM oc_users WHERE uid = 'Alice';
            INSERT INTO oc_storages (id, available) VALUES ('home::{UID}', 1);""")
        storage = int(nextcloud(f"SELECT numeric_id FROM oc_storages WHERE id = 'home::{UID}'"))
        ids: dict[str, int] = {}
        rows, activities = [], []

        def node(path: str, mime: str, size: int, mtime: int):
            nonlocal fileid
            fileid += 1
            parent, _, name = path.rpartition("/")
            rows.append((fileid, storage, path, hashlib.md5(path.encode()).hexdigest(),
                         ids.get(parent, -1), name, int(mimes[mime]), size, mtime, mtime,
                         hashlib.md5(f"{path} {mtime}".encode()).hexdigest(), 31))
            return fileid

        def folder(path: str):
            if path and path not in ids:
                folder(path.rpartition("/")[0])
                (HOME / path).mkdir(parents=True, exist_ok=True)
                ids[path] = node(path, "httpd/unix-directory", 0, T0)

        def file(path: str, mime: str, body: bytes, mtime: int) -> int:
            folder(path.rpartition("/")[0])
            (HOME / path).write_bytes(body)
            self.bytes += len(body)
            return node(path, mime, len(body), mtime)

        ids[""] = node("", "httpd/unix-directory", 0, T0)
        for i in range(a.files):
            suffix, mime = SUFFIXES[i % 4]
            name = f"Area {i // FOLDER // 20}/Folder {i // FOLDER}/file {i}{suffix}"
            body = content(i, 0)
            fid = file(f"files/{name}", mime, body, T0 + i)
            self.files[name] = (len(body), hashlib.sha256(body).hexdigest())
            if i < a.versions:
                file(f"files_versions/{name}.v{T0 - 100 - i}", mime, content(i, 1), T0 - 100 - i)
                self.versions += 1
            if i < a.activities:
                activities.append((int(time.time()) - i, 30, "file_created", UID, UID, "files",
                                   "created_self", f'[{{"{fid}":"/{name}"}}]', "", "[]",
                                   f"/{name}", "", "files", fid))
        for i in range(a.large):
            name, size = f"Large/video {i}.bin", a.large_mib << 20
            folder("files/Large")
            digest, r = hashlib.sha256(), random.Random(f"large {i}")
            with open(HOME / "files" / name, "wb") as f:
                for _ in range(a.large_mib):
                    part = r.randbytes(1 << 20)
                    f.write(part)
                    digest.update(part)
            node(f"files/{name}", "application/octet-stream", size, T0)
            self.files[name] = (size, digest.hexdigest())
            self.bytes += size
        insert("oc_filecache", "fileid, storage, path, path_hash, parent, name, mimetype, size, "
                               "mtime, storage_mtime, etag, permissions", rows)
        insert("oc_activity", '"timestamp", priority, type, "user", affecteduser, app, subject, '
                              "subjectparams, message, messageparams, file, link, object_type, "
                              "object_id", activities)

        secret = re.search(r"'secret' => '(.*)'", (SOURCE / "config/config.php").read_text())[1]
        token = hashlib.sha512((APP_PASSWORD + secret).encode()).hexdigest()
        insert("oc_authtoken", "uid, login_name, name, token, type, version",
               [(UID, UID, "Phone", token, 1, 2)])
        principal = f"principals/users/{UID}"
        nextcloud(f"""INSERT INTO oc_calendars (principaluri, displayname, uri, components)
                VALUES ('{principal}', 'Personal', 'personal', 'VEVENT,VTODO');
            INSERT INTO oc_addressbooks (principaluri, displayname, uri)
                VALUES ('{principal}', 'Contacts', 'contacts');""")
        calendar = int(nextcloud(f"SELECT id FROM oc_calendars WHERE principaluri = '{principal}'"))
        book = int(nextcloud(f"SELECT id FROM oc_addressbooks WHERE principaluri = '{principal}'"))
        events, cards = [], []
        for i in range(a.events):
            ics = cal("BEGIN:VEVENT", f"UID:bulk-{i}", "DTSTAMP:20240101T000000Z",
                      f"DTSTART:20{10 + i % 20}0{1 + i % 9}{10 + i % 18}T090000Z", "DURATION:PT1H",
                      f"SUMMARY:Event {i}", "END:VEVENT").decode()
            events.append((ics, f"bulk-{i}.ics", calendar, T0, hashlib.md5(ics.encode()).hexdigest(),
                           len(ics), "VEVENT", f"bulk-{i}"))
        for i in range(a.contacts):
            vcf = (f"BEGIN:VCARD\r\nVERSION:3.0\r\nUID:bulk-{i}\r\nFN:Person {i}\r\nN:{i};Person;;;\r\n"
                   f"EMAIL:p{i}@example.org\r\nEND:VCARD\r\n")
            cards.append((book, vcf, f"bulk-{i}.vcf", T0, hashlib.md5(vcf.encode()).hexdigest(),
                          len(vcf), f"bulk-{i}"))
        insert("oc_calendarobjects", "calendardata, uri, calendarid, lastmodified, etag, size, "
                                     "componenttype, uid", events)
        insert("oc_cards", "addressbookid, carddata, uri, lastmodified, etag, size, uid", cards)
        print(f"generated {len(self.files)} files, {len(ids)} folders, {self.versions} versions, "
              f"{self.bytes >> 20} MiB; {len(activities)} activities, {a.events} events, "
              f"{a.contacts} contacts")

    def remove(self):
        shutil.rmtree(HOME, ignore_errors=True)
        principal = f"principals/users/{UID}"
        nextcloud(f"""
            DELETE FROM oc_filecache WHERE storage IN
                (SELECT numeric_id FROM oc_storages WHERE id = 'home::{UID}');
            DELETE FROM oc_storages WHERE id = 'home::{UID}';
            DELETE FROM oc_activity WHERE affecteduser = '{UID}';
            DELETE FROM oc_calendarobjects WHERE calendarid IN
                (SELECT id FROM oc_calendars WHERE principaluri = '{principal}');
            DELETE FROM oc_calendars WHERE principaluri = '{principal}';
            DELETE FROM oc_cards WHERE addressbookid IN
                (SELECT id FROM oc_addressbooks WHERE principaluri = '{principal}');
            DELETE FROM oc_addressbooks WHERE principaluri = '{principal}';
            DELETE FROM oc_authtoken WHERE uid = '{UID}';
            DELETE FROM oc_users WHERE uid = '{UID}';""")


def stored() -> int:
    """Files and versions whose content is over."""
    return int(sql("SELECT COUNT(*) FROM inplace.nc_import_content"))


def run(what: str, *args: str, kill_at: int | None = None) -> str:
    """One importer; killed once `kill_at` files and versions are stored."""
    began = time.monotonic()
    p = subprocess.Popen([CLI, "nextcloud", "import", *FROM, "--user", UID, *args], text=True,
                         stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                         env={**os.environ, "RUST_LOG": "error",
                              # Meant for the server's requests. With it a large
                              # account could not be removed to be imported
                              # again, here a small one could not.
                              "OXICLOUD_DB_STATEMENT_TIMEOUT_SECS": "1"})
    out: list[str] = []
    reader = threading.Thread(target=lambda: out.extend(p.stdout))
    reader.start()
    # Not from wait4: that counts this script's own memory in.
    peak = [0]

    def watch():
        while m := re.search(r"VmHWM:\s+(\d+)", Path(f"/proc/{p.pid}/status").read_text()):
            peak[0] = int(m[1]) >> 10
            time.sleep(0.2)
    watcher = threading.Thread(target=watch)
    watcher.start()
    if kill_at is not None:
        while p.poll() is None and stored() < kill_at:
            time.sleep(0.2)
        p.kill()
    reader.join()
    watcher.join()  # ends with the process: a zombie has no memory
    p.wait()
    text = "".join(out)
    print("    " + text.strip().replace("\n", "\n    "))
    print(f"  {what}: {time.monotonic() - began:.0f} s, peak memory {peak[0]} MiB, "
          f"{stored()} contents stored")
    if kill_at is None:
        check(p.returncode == 0, f"{what}: exit code 0")
        if p.returncode:
            raise SystemExit(f"{what} failed")
    else:
        check(p.returncode == -9, f"{what}: was still running when it was killed")
    return text


def complete(account: Account, server: Server, what: str):
    """Everything is there once, and holds what it held in Nextcloud."""
    a = account.a
    drive = f"(SELECT d.id FROM storage.drives d JOIN auth.users u ON u.id = d.default_for_user " \
            f"WHERE u.username = '{UID.lower()}')"
    same(sql(f"SELECT COUNT(*), SUM(size) FROM storage.files WHERE drive_id = {drive}"),
         f"{len(account.files)}|{sum(s for s, _ in account.files.values())}", f"{what}: files")
    same(sql("SELECT COUNT(*) FROM inplace.nc_file_versions v JOIN storage.files f ON f.id = v.file_id "
             f"WHERE f.drive_id = {drive}"), str(account.versions), f"{what}: versions")
    for table, n in {"caldav.calendar_events": a.events, "carddav.contacts": a.contacts}.items():
        owner = ("calendar_id IN (SELECT id FROM caldav.calendars" if "caldav" in table
                 else "address_book_id IN (SELECT id FROM carddav.address_books")
        same(sql(f"SELECT COUNT(*) FROM {table} WHERE {owner} WHERE owner_id = "
                 f"(SELECT id FROM auth.users WHERE username = '{UID.lower()}'))"), str(n),
             f"{what}: {table}")
    # Counted too low, content still needed would be collected. A killed run
    # leaves some too high, one for each content it had in hand; upstream's
    # job `manifests_consistency` puts that right.
    low, high = map(int, sql("""
        SELECT COALESCE(SUM(GREATEST(n - ref_count, 0)), 0), COALESCE(SUM(GREATEST(ref_count - n, 0)), 0)
          FROM (SELECT m.ref_count,
                       (SELECT COUNT(*) FROM storage.files f WHERE f.blob_hash = m.file_hash)
                     + (SELECT COUNT(*) FROM inplace.nc_file_versions v WHERE v.blob_hash = m.file_hash) AS n
                  FROM storage.chunk_manifests m) AS counted""").split("|"))
    check(low == 0 and high <= PARALLEL * len(a.kill_at),
          f"{what}: references to contents", f"{low} missing, {high} too many")

    server.start()
    try:
        c = Client(server.base, UID, APP_PASSWORD)
        names = random.Random(0).sample(sorted(account.files), min(200, len(account.files)))
        for name in {*names, *(n for n in account.files if n.startswith("Large/"))}:
            _, body = c.request("GET", f"{c.files}/{q(name)}", ok=(200,))
            same((len(body), hashlib.sha256(body).hexdigest()), account.files[name],
                 f"{what}: content of {name}")
    finally:
        server.stop()


ADMIN = ("bulk-admin", "Password-of-the-bulk-test-1")


def create_admin(server: Server):
    body = dict(zip(("username", "password", "email"), (*ADMIN, "admin@example.org")))
    urllib.request.urlopen(urllib.request.Request(
        f"{server.base}/api/setup", json.dumps(body).encode(),
        {"Content-Type": "application/json"}), timeout=60).close()


def delete_account(server: Server):
    """An administrator deletes the account as the Nextcloud apps' API has it.
    Regression pin: this failed for large accounts. Removing one takes longer
    than the server gives a statement (30 s, here a fraction of a second) and
    than a proxy waits for an answer (here half a second), and either undid
    all of it."""
    os.environ["OXICLOUD_DB_STATEMENT_TIMEOUT_SECS"] = "1"
    try:
        server.start()
    finally:
        del os.environ["OXICLOUD_DB_STATEMENT_TIMEOUT_SECS"]
    account = f"SELECT COUNT(*) FROM auth.users WHERE username = '{UID.lower()}'"
    try:
        same(sql(account), "1", "delete: the account is there")
        began = time.monotonic()
        login = base64.b64encode(":".join(ADMIN).encode()).decode()
        try:
            with urllib.request.urlopen(urllib.request.Request(
                    f"{server.base}/ocs/v2.php/cloud/users/{UID}?format=json", method="DELETE",
                    headers={"Authorization": f"Basic {login}", "OCS-APIRequest": "true"}),
                    timeout=0.5) as r:
                answer = f"HTTP {r.status}"
        except urllib.error.HTTPError as e:
            answer = f"HTTP {e.code}"
        except OSError:
            answer = "hung up"
        while sql(account) != "0" and time.monotonic() - began < 300:
            time.sleep(1)
        print(f"  delete: {answer}, gone after {time.monotonic() - began:.0f} s")
        same(sql(account), "0", "delete: the account is gone")
        same(sql("SELECT COUNT(*) FROM storage.files"), "0", "delete: and its files")
    finally:
        server.stop()


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawTextHelpFormatter)
    p.add_argument("--base-url", required=True)
    p.add_argument("--server-config", required=True)
    p.add_argument("--files", type=int, default=20_000)
    p.add_argument("--versions", type=int, default=4_000)
    p.add_argument("--large", type=int, default=2, help="number of large files")
    p.add_argument("--large-mib", type=int, default=512)
    p.add_argument("--activities", type=int, default=20_000)
    p.add_argument("--events", type=int, default=2_000)
    p.add_argument("--contacts", type=int, default=500)
    p.add_argument("--kill-at", type=float, nargs="*", default=[0.4, 0.95],
                   help="kill it when this share of the contents is stored")
    a = p.parse_args()
    server = Server(a.base_url, a.server_config)
    account = Account(a)
    try:
        account.generate()
        contents = len(account.files) + account.versions
        # The server's first start applies the migrations.
        server.start()
        create_admin(server)
        server.stop()
        had = 0
        for share in a.kill_at:
            run(f"killed at {share:.0%}", kill_at=int(contents * share))
            had = stored()
        out = run("import")
        reused = int(re.search(r"(\d+) already stored", out)[1])
        same(reused, had, "contents the killed runs had stored are not read again")
        complete(account, server, "import")
        out = run("nothing changed", "--replace")
        same(int(re.search(r"(\d+) already stored", out)[1]), contents,
             "unchanged contents are not read again")
        complete(account, server, "--replace")
        delete_account(server)
    finally:
        account.remove()
    if FAILED:
        raise SystemExit(f"{len(FAILED)} checks failed")
    print("all checks passed")


if __name__ == "__main__":
    main()
