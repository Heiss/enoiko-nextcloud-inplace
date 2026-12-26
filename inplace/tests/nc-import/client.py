"""The requests a Nextcloud client sends, for seeding Nextcloud and for
asking Enoiko the same questions afterwards. Standard library only."""

from __future__ import annotations

import base64
import hashlib
import hmac
import json
import re
import struct
import time
import urllib.error
import urllib.parse
import urllib.request
from email.utils import parsedate_to_datetime
import xml.etree.ElementTree as ET

NS = {"d": "DAV:", "oc": "http://owncloud.org/ns", "nc": "http://nextcloud.org/ns",
      "c": "urn:ietf:params:xml:ns:caldav", "card": "urn:ietf:params:xml:ns:carddav",
      "a": "http://apple.com/ns/ical/", "cs": "http://calendarserver.org/ns/"}


def q(path: str) -> str:
    return urllib.parse.quote(path)


def multistatus(body: bytes) -> dict[str, dict[str, ET.Element]]:
    """href (decoded) → {tag: element} of the props answered with 200."""
    out = {}
    for r in ET.fromstring(body).findall("d:response", NS):
        href = urllib.parse.unquote(r.findtext("d:href", namespaces=NS))
        props = {}
        for ps in r.findall("d:propstat", NS):
            if " 200 " in (ps.findtext("d:status", namespaces=NS) or "") + " ":
                props.update({p.tag: p for p in ps.find("d:prop", NS)})
        out[href] = props
    return out


def prop(props: dict, name: str) -> str | None:
    ns, tag = name.split(":")
    el = props.get(f"{{{NS[ns]}}}{tag}")
    return None if el is None else (el.text or "")


def propfind_body(*names: str) -> bytes:
    xmlns = " ".join(f'xmlns:{k}="{v}"' for k, v in NS.items())
    return (f'<?xml version="1.0"?><d:propfind {xmlns}><d:prop>'
            + "".join(f"<{n}/>" for n in names) + "</d:prop></d:propfind>").encode()


def totp(secret: str, offset: int = 0) -> str:
    """RFC 6238 code of the current 30 s step, or one next to it."""
    key = base64.b32decode(secret + "=" * (-len(secret) % 8))
    digest = hmac.new(key, struct.pack(">Q", int(time.time()) // 30 + offset), "sha1").digest()
    at = digest[-1] & 15
    return f"{(struct.unpack('>I', digest[at:at + 4])[0] & 0x7fffffff) % 10**6:06d}"


def oauth_token(base: str, client: dict, **form) -> tuple[int, dict]:
    """The token request of an OAuth2 client."""
    data = {"client_id": client["id"], "client_secret": client["secret"], **form}
    req = urllib.request.Request(f"{base}/apps/oauth2/api/v1/token", method="POST",
                                 data=urllib.parse.urlencode(data).encode())
    try:
        with urllib.request.urlopen(req, timeout=60) as r:
            return r.status, json.loads(r.read())
    except urllib.error.HTTPError as e:
        return e.code, json.loads(e.read())


class Client:
    def __init__(self, base: str, uid: str, password: str):
        self.base, self.uid = base.rstrip("/"), uid
        token = base64.b64encode(f"{uid}:{password}".encode()).decode()
        self.auth = f"Basic {token}"
        self.files = f"/remote.php/dav/files/{q(uid)}"
        self._dirs = {""}

    def request(self, method, path, body=None, headers=None, ok=None):
        hdrs = {"Authorization": self.auth, "OCS-APIRequest": "true", **(headers or {})}
        for attempt in range(5):
            req = urllib.request.Request(self.base + path, data=body, method=method, headers=hdrs)
            try:
                with urllib.request.urlopen(req, timeout=120) as r:
                    status, data = r.status, r.read()
            except urllib.error.HTTPError as e:
                status, data = e.code, e.read()
            # Nextcloud answers 423/503 when two requests meet on a lock.
            if status not in (423, 503) or attempt == 4:
                break
            time.sleep(0.5)
        if ok and status not in ok:
            raise SystemExit(f"{method} {path} as {self.uid} → {status}: {data[:400]!r}")
        return status, data

    # ── files ────────────────────────────────────────────────────────────
    def mkdirs(self, path: str):
        parts = [p for p in path.split("/") if p]
        for i in range(1, len(parts) + 1):
            d = "/".join(parts[:i])
            if d not in self._dirs:
                self.request("MKCOL", f"{self.files}/{q(d)}", ok=(201, 405))
                self._dirs.add(d)

    def put_file(self, path: str, body: bytes, mtime: int):
        self.request("PUT", f"{self.files}/{q(path)}", body=body, ok=(201, 204),
                     headers={"X-OC-Mtime": str(mtime), "Content-Type": "application/octet-stream"})

    def delete_file(self, path: str):
        self.request("DELETE", f"{self.files}/{q(path)}", ok=(204,))
        self._dirs = {d for d in self._dirs if d != path and not d.startswith(path + "/")}

    def purge(self, *names: str):
        """Remove files of these names from the trash."""
        for t in self.trash():
            if t["name"] in names:
                self.request("DELETE", f"/remote.php/dav/trashbin/{q(self.uid)}/trash/{q(t['segment'])}",
                             ok=(204,))

    def tagged_by_rule(self, wanted: dict[str, list[str]] | list[str]) -> dict[str, list[str]]:
        """Upload files of these names and see which tags rules give them.
        Enoiko does so a moment later, so it gets some time for `wanted`."""
        for name in wanted:
            self.put_file(name, b"text", 1_700_000_000)
        tree = {name: f for name, f in self.tree().items() if name in wanted}
        for _ in range(40):
            tags = self.tags(tree)
            got = {name: [t[0] for t in tags.get(name, [])] for name in wanted}
            if got == wanted or isinstance(wanted, list):
                break
            time.sleep(0.5)
        for name in wanted:
            self.delete_file(name)
        self.purge(*wanted)
        return got

    def favorite(self, path: str):
        self.request("PROPPATCH", f"{self.files}/{q(path)}", ok=(207,), body=(
            '<?xml version="1.0"?><d:propertyupdate xmlns:d="DAV:" '
            'xmlns:oc="http://owncloud.org/ns"><d:set><d:prop><oc:favorite>1</oc:favorite>'
            "</d:prop></d:set></d:propertyupdate>").encode())

    def _tags(self, url: str) -> list[list[str]]:
        """id, name, visible, assignable and colour of the tags listed at `url`."""
        _, data = self.request("PROPFIND", url, ok=(207,), headers={"Depth": "1"}, body=propfind_body(
            "oc:id", "oc:display-name", "oc:user-visible", "oc:user-assignable", "nc:color"))
        rows = ([prop(p, k) or "" for k in ("oc:id", "oc:display-name", "oc:user-visible",
                                            "oc:user-assignable", "nc:color")]
                for p in multistatus(data).values())
        return sorted((r for r in rows if r[1]), key=lambda r: r[1])

    def tag(self, fileid: str, name: str):
        tag = next(t[0] for t in self._tags("/remote.php/dav/systemtags/") if t[1] == name and t[3] == "true")
        self.request("PUT", f"/remote.php/dav/systemtags-relations/files/{fileid}/{tag}", ok=(201,))

    def tags(self, tree: dict[str, dict]) -> dict[str, list]:
        """path → the tags the account sees on it, without their ids."""
        found = {path: [t[1:] for t in self._tags(f"/remote.php/dav/systemtags-relations/files/{f['fileid']}/")]
                 for path, f in tree.items()}
        return {path: t for path, t in found.items() if t}

    def tree(self) -> dict[str, dict]:
        """path → what the desktop client compares against its journal."""
        out, todo = {}, [""]
        while todo:
            d = todo.pop()
            _, data = self.request("PROPFIND", f"{self.files}/{q(d)}", ok=(207,),
                                   headers={"Depth": "1"}, body=propfind_body(
                "d:resourcetype", "d:getlastmodified", "d:getcontentlength", "d:getetag",
                "d:getcontenttype", "oc:id", "oc:fileid", "oc:favorite", "oc:checksums"))
            prefix = f"/remote.php/dav/files/{self.uid}/"
            for href, props in multistatus(data).items():
                path = href[len(prefix):].strip("/")
                if path == d.strip("/") and path:
                    continue
                rt = props.get("{DAV:}resourcetype")
                is_dir = rt is not None and rt.find("d:collection", NS) is not None
                if path == "" and d != "":
                    continue
                out[path] = {"dir": is_dir, "fileid": prop(props, "oc:fileid"),
                             "id": prop(props, "oc:id"), "etag": prop(props, "d:getetag"),
                             "mtime": prop(props, "d:getlastmodified"),
                             "size": prop(props, "d:getcontentlength"),
                             "type": prop(props, "d:getcontenttype"),
                             "favorite": prop(props, "oc:favorite")}
                if is_dir and path:
                    todo.append(path)
        return out

    def versions(self, tree: dict[str, dict]) -> dict[str, dict]:
        """path → version name → label and content, of every file that has any."""
        out = {}
        for path, f in tree.items():
            base = f"/remote.php/dav/versions/{q(self.uid)}/versions/{f['fileid']}"
            if f["dir"]:
                continue
            _, data = self.request("PROPFIND", base, ok=(207,), headers={"Depth": "1"},
                                   body=propfind_body("nc:version-label"))
            found = {href.rsplit("/", 1)[1]: prop(p, "nc:version-label") or ""
                     for href, p in multistatus(data).items() if href.rstrip("/") != base}
            # Nextcloud lists the current content as well, but does not serve it.
            found.pop(str(int(parsedate_to_datetime(f["mtime"]).timestamp())), None)
            if found:
                out[path] = {v: [label, hashlib.sha256(
                    self.request("GET", f"{base}/{v}", ok=(200,))[1]).hexdigest()]
                    for v, label in found.items()}
        return out

    def label_version(self, fileid: str, version: str, label: str):
        self.request("PROPPATCH", f"/remote.php/dav/versions/{q(self.uid)}/versions/{fileid}/{version}",
                     ok=(207,), body=(
            '<?xml version="1.0"?><d:propertyupdate xmlns:d="DAV:" xmlns:nc="http://nextcloud.org/ns">'
            f"<d:set><d:prop><nc:version-label>{label}</nc:version-label></d:prop></d:set>"
            "</d:propertyupdate>").encode())

    def favorites(self) -> list[str]:
        return sorted(p for p, v in self.tree().items() if v["favorite"] == "1")

    def trash(self) -> list[dict]:
        _, data = self.request("PROPFIND", f"/remote.php/dav/trashbin/{q(self.uid)}/trash/", ok=(207,),
                               headers={"Depth": "1"}, body=propfind_body(
            "d:resourcetype", "nc:trashbin-filename", "nc:trashbin-original-location",
            "nc:trashbin-deletion-time", "d:getcontentlength"))
        out = []
        for href, props in multistatus(data).items():
            name = prop(props, "nc:trashbin-filename")
            if name:
                out.append({"segment": href.rstrip("/").rsplit("/", 1)[1], "name": name,
                            "location": prop(props, "nc:trashbin-original-location"),
                            "deleted": prop(props, "nc:trashbin-deletion-time")})
        return sorted(out, key=lambda t: t["segment"])

    def customise(self, calendar: str, name: str, color: str):
        """Name and colour a calendar for oneself, as a client's settings do."""
        self.request("PROPPATCH", f"/remote.php/dav/calendars/{q(self.uid)}/{calendar}/", ok=(207,), body=(
            '<?xml version="1.0"?><d:propertyupdate xmlns:d="DAV:" xmlns:a="http://apple.com/ns/ical/"><d:set>'
            f"<d:prop><d:displayname>{name}</d:displayname><a:calendar-color>{color}</a:calendar-color></d:prop>"
            "</d:set></d:propertyupdate>").encode())

    def arrange(self, calendar: str, **settings: str):
        """Hide a calendar, give it a place, or say it does not count as busy."""
        names = {"hidden": "<o:calendar-enabled>0</o:calendar-enabled>",
                 "order": f"<a:calendar-order>{settings.get('order')}</a:calendar-order>",
                 "free": "<c:schedule-calendar-transp><c:transparent/></c:schedule-calendar-transp>"}
        self.request("PROPPATCH", f"/remote.php/dav/calendars/{q(self.uid)}/{calendar}/", ok=(207,), body=(
            '<?xml version="1.0"?><d:propertyupdate xmlns:d="DAV:" xmlns:a="http://apple.com/ns/ical/" '
            'xmlns:c="urn:ietf:params:xml:ns:caldav" xmlns:o="http://owncloud.org/ns"><d:set>'
            f"<d:prop>{''.join(names[s] for s in settings)}</d:prop></d:set></d:propertyupdate>").encode())

    def notes_settings(self, **change) -> dict:
        body = json.dumps(change).encode() if change else None
        _, data = self.request("PUT" if change else "GET", "/index.php/apps/notes/api/v1/settings", body=body,
                               headers={"Content-Type": "application/json"}, ok=(200,))
        return json.loads(data)

    def profile(self) -> dict:
        """What `cloud/user` and the profile page say, without addresses of
        the server and without what other steps set."""
        ocs = lambda p: json.loads(  # noqa: E731
            self.request("GET", f"/ocs/v2.php/{p}?format=json", ok=(200,))[1])["ocs"]["data"]
        fields = ("phone", "address", "website", "twitter", "bluesky", "fediverse", "organisation", "role", "headline",
                  "biography", "profile_enabled", "pronouns", "timezone", "additional_mail")
        account, page = ocs("cloud/user"), ocs(f"profile/{q(self.uid)}")
        page["actions"] = [[a[k] for k in ("id", "title", "target")] for a in page["actions"]]
        return {"page": page} | {k: v for k, v in account.items() if k in fields or k.endswith("Scope")}

    def picture(self) -> bytes:
        return self.request("GET", f"/index.php/avatar/{q(self.uid)}/512", ok=(200,))[1]

    def set_picture(self, png: bytes):
        """A square one: others Nextcloud wants cropped."""
        self.request("POST", "/index.php/avatar", ok=(200,), body=(
            b'--X\r\nContent-Disposition: form-data; name="files[]"; filename="me.png"\r\n'
            b"Content-Type: image/png\r\n\r\n" + png + b"\r\n--X--\r\n"),
            headers={"Content-Type": "multipart/form-data; boundary=X"})

    def register_phone(self, key: str) -> dict:
        """What the apps do when an account is added: ask for pushes."""
        _, data = self.request("POST", "/ocs/v2.php/apps/notifications/api/v2/push?format=json", ok=(201,),
                               headers={"Content-Type": "application/json"}, body=json.dumps({
                                   "pushTokenHash": hashlib.sha512(self.uid.encode()).hexdigest(),
                                   "devicePublicKey": key,
                                   "proxyServer": "https://push.example.com/"}).encode())
        return json.loads(data)["ocs"]["data"]

    def lock(self, path: str, fileid: str) -> list[str | None]:
        self.request("PUT", f"/ocs/v2.php/apps/files_lock/lock/{fileid}?format=json", ok=(200,))
        return self.lock_on(path)

    def lock_on(self, path: str) -> list[str | None]:
        """Who locked a file by hand, when, and as what."""
        names = ("nc:lock", "nc:lock-owner", "nc:lock-owner-type", "nc:lock-time", "nc:lock-token")
        _, data = self.request("PROPFIND", f"{self.files}/{q(path)}", ok=(207,), headers={"Depth": "0"},
                               body=propfind_body(*names))
        (props,) = multistatus(data).values()
        return [prop(props, n) for n in names]

    def account(self) -> dict:
        """Everything of the account's own that `verify.compare` looks at."""
        cals = f"/remote.php/dav/calendars/{q(self.uid)}"
        books = f"/remote.php/dav/addressbooks/users/{q(self.uid)}"
        tree = self.tree()
        calendars, addressbooks = self.collections(cals, "calendar"), self.collections(books, "addressbook")
        return {"tree": tree, "versions": self.versions(tree), "tags": self.tags(tree),
                "favorites": sorted(p for p, v in tree.items() if v["favorite"] == "1"),
                "trash": self.trash(), "albums": self.albums(), "subscriptions": self.subscriptions(),
                "calendars": calendars, "addressbooks": addressbooks,
                "objects": self.objects(cals, calendars), "cards": self.objects(books, addressbooks)}

    def recent_contacts(self) -> list[str]:
        """The cards of "Recently contacted"."""
        book = f"/remote.php/dav/addressbooks/users/{q(self.uid)}/z-app-generated--contactsinteraction--recent"
        return sorted(self.request("GET", f"{book}/{q(uri)}", ok=(200,))[1].decode() for uri in self.object_uris(book))

    def comment(self, fileid: str, message: str):
        self.request("POST", f"/remote.php/dav/comments/files/{fileid}", ok=(201,),
                     headers={"Content-Type": "application/json"},
                     body=json.dumps({"actorType": "users", "verb": "comment", "message": message}).encode())

    def comments(self, fileid: str) -> list[list]:
        """The comments on a file, newest first, as the account sees them; and
        how far it has read."""
        keys = ("oc:actorType", "oc:actorId", "oc:actorDisplayName", "oc:verb", "oc:message",
                "oc:creationDateTime", "oc:isUnread", "oc:readMarker")
        _, data = self.request("PROPFIND", f"/remote.php/dav/comments/files/{fileid}", ok=(207,),
                               headers={"Depth": "1"}, body=propfind_body(*keys))
        return [[prop(p, k) or "" for k in keys] for p in multistatus(data).values()]

    def status(self, **change) -> dict | None:
        """The account's online status; `status=…` or a message sets it first."""
        url = "/ocs/v2.php/apps/user_status/api/v1/user_status"
        kind = {"statusType": "/status", "message": "/message/custom", "messageId": "/message/predefined"}
        for key, value in change.items():
            self.request("PUT", url + kind[key], ok=(200,), headers={"Content-Type": "application/json"},
                         body=json.dumps({key: value, "statusIcon": "🎄", "clearAt": 2_100_000_000}
                                         if key == "message" else {key: value}).encode())
        status, data = self.request("GET", f"{url}?format=json", ok=(200, 404))
        return json.loads(data)["ocs"]["data"] if status == 200 else None

    def activities(self) -> list[dict]:
        """The stream on files and shares, newest first. One entry a page:
        Nextcloud folds neighbours into one."""
        url = "/ocs/v2.php/apps/activity/api/v2/activity?format=json"
        status, data = self.request("GET", f"{url}&limit=50", ok=(200, 304))
        if status == 304:
            return []
        # Nextcloud also answers 304 for a page of entries it cannot show, so
        # that is the end only when it goes on for a while.
        out, empty = [], 0
        since = json.loads(data)["ocs"]["data"][0]["activity_id"] + 1
        while since > 0 and empty < 40:
            status, data = self.request("GET", f"{url}&limit=1&since={since}", ok=(200, 304))
            if status == 304:
                since, empty = since - 1, empty + 1
                continue
            (e,), empty = json.loads(data)["ocs"]["data"], 0
            since = e["activity_id"]
            if e["app"] not in ("files", "files_sharing", "sharebymail", "comments"):
                continue
            rich, params = e["subject_rich"]
            shown = {k: [p["type"], str(p["id"]), p["name"], p.get("path")] for k, p in params.items()
                     if k != "remote-address-hash"}
            entry = {k: e[k] for k in ("activity_id", "app", "type", "user", "subject", "object_id",
                                       "object_name", "message", "link", "icon", "datetime")}
            text = json.dumps({**entry, "rich": rich, "params": shown}, ensure_ascii=False)
            # Nextcloud leaks its storage path into favourites, and doubles
            # the slash of the top folder.
            text = text.replace(f'"object_name": "files/{self.uid}/', '"object_name": "/')
            text = text.replace(f"files/{self.uid}/", "")
            text = re.sub(r"https?://[^/\"]+", "", text).replace("//", "/")
            out.append(json.loads(text))
        return out

    # ── calendars, address books ─────────────────────────────────────────
    def collections(self, home: str, kind: str) -> dict[str, dict]:
        want = {"calendar": "{%s}calendar" % NS["c"],
                "addressbook": "{%s}addressbook" % NS["card"]}[kind]
        _, data = self.request("PROPFIND", home + "/", ok=(207,), headers={"Depth": "1"},
                               body=propfind_body("d:resourcetype", "d:displayname", "a:calendar-color",
                                                  "c:supported-calendar-component-set", "d:current-user-privilege-set",
                                                  "d:owner", "oc:owner-principal", "oc:read-only",
                                                  "oc:calendar-enabled", "a:calendar-order",
                                                  "c:schedule-calendar-transp"))
        out = {}
        for href, props in multistatus(data).items():
            rt = props.get("{DAV:}resourcetype")
            if rt is not None and rt.find(want) is not None:
                out[href.rstrip("/").rsplit("/", 1)[1]] = {
                    "name": prop(props, "d:displayname"), "color": prop(props, "a:calendar-color"),
                    "for": self._components(props),
                    "may": sorted({p.tag.split("}")[1] for p in props["{DAV:}current-user-privilege-set"].iter()
                                   if not p.tag.endswith("}privilege")} - {"current-user-privilege-set"}),
                    "owner": self._href(props, "{DAV:}owner"), "shared by": prop(props, "oc:owner-principal"),
                    "read only": prop(props, "oc:read-only"),
                    "shown": prop(props, "oc:calendar-enabled"), "order": prop(props, "a:calendar-order"),
                    "counts": [e.tag.split("}")[1] for e in
                               props.get("{%s}schedule-calendar-transp" % NS["c"], ())]}
        return out

    @staticmethod
    def _href(props, name: str) -> str | None:
        el = props.get(name)
        return None if el is None else el.findtext("d:href", namespaces=NS)

    @staticmethod
    def _components(props) -> list[str]:
        """Events, tasks or both. Enoiko has no journals."""
        el = props.get("{%s}supported-calendar-component-set" % NS["c"])
        return sorted(c.get("name") for c in (() if el is None else el) if c.get("name") != "VJOURNAL")

    def subscribe(self, uri: str, properties: str):
        self.request("MKCOL", f"/remote.php/dav/calendars/{q(self.uid)}/{uri}/", ok=(201,),
                     headers={"Content-Type": "application/xml; charset=utf-8"}, body=(
            '<d:mkcol xmlns:d="DAV:" xmlns:cs="http://calendarserver.org/ns/" '
            'xmlns:a="http://apple.com/ns/ical/"><d:set><d:prop><d:resourcetype><d:collection/>'
            f"<cs:subscribed/></d:resourcetype>{properties}</d:prop></d:set></d:mkcol>").encode())

    def subscriptions(self) -> dict[str, dict]:
        """Subscribed web calendars as a client sees them that fetches them itself."""
        names = ("d:displayname", "a:calendar-color", "a:calendar-order", "a:refreshrate", "cs:subscribed-strip-todos",
                 "cs:subscribed-strip-alarms", "cs:subscribed-strip-attachments")
        _, data = self.request("PROPFIND", f"/remote.php/dav/calendars/{q(self.uid)}/", ok=(207,),
                               headers={"Depth": "1"}, body=propfind_body("d:resourcetype", "cs:source", *names))
        out = {}
        for href, props in multistatus(data).items():
            source = props.get("{%s}source" % NS["cs"])
            if source is not None and (url := source.find("d:href", NS)) is not None:
                out[href.rstrip("/").rsplit("/", 1)[1]] = {"source": url.text} | {n: prop(props, n) for n in names}
        return out

    def reminder(self, fileid: str, due: str | None = None) -> str | None:
        """Set a file's reminder, or say when it is due."""
        url = f"/ocs/v2.php/apps/files_reminders/api/v1/{fileid}?format=json"
        if due:
            self.request("PUT", url, body=json.dumps({"dueDate": due}).encode(), ok=(201,),
                         headers={"Content-Type": "application/json"})
            return due
        return json.loads(self.request("GET", url, ok=(200,))[1])["ocs"]["data"]["dueDate"]

    def dashboard(self, *new: list[str]) -> list[list[str]]:
        """Set which widgets and statuses the dashboard shows, or read them."""
        url, out = "/ocs/v2.php/apps/dashboard/api/v3/{}?format=json", []
        for key, value in zip(("layout", "statuses"), new or (None, None)):
            body = None if value is None else json.dumps({key: value}).encode()
            _, answer = self.request("GET" if body is None else "POST", url.format(key), body=body,
                                     ok=(200,), headers={"Content-Type": "application/json"})
            out.append(json.loads(answer)["ocs"]["data"][key])
        return out

    def album(self, name: str, *paths: str, location: str | None = None):
        """Create an album if it is not there, and add photos to it."""
        url = f"/remote.php/dav/photos/{q(self.uid)}/albums/{q(name)}"
        self.request("MKCOL", url, ok=(201, 405))
        for p in paths:
            self.request("COPY", f"{self.files}/{q(p)}", ok=(201,), headers={
                "Destination": f"{self.base}{url}/{q(p.rsplit('/', 1)[-1])}"})
        if location:
            self.request("PROPPATCH", url, ok=(207,), body=(
                '<?xml version="1.0"?><d:propertyupdate xmlns:d="DAV:" xmlns:nc="http://nextcloud.org/ns">'
                f"<d:set><d:prop><nc:location>{location}</nc:location></d:prop></d:set>"
                "</d:propertyupdate>").encode())

    def share_album(self, name: str, *collaborators: tuple[int, str]):
        """Kinds: 0 an account, 1 a group, 3 a new public link."""
        self.request("PROPPATCH", f"/remote.php/dav/photos/{q(self.uid)}/albums/{q(name)}", ok=(207,), body=(
            '<?xml version="1.0"?><d:propertyupdate xmlns:d="DAV:" xmlns:nc="http://nextcloud.org/ns">'
            f"<d:set><d:prop><nc:collaborators>{json.dumps([{'id': i, 'type': k} for k, i in collaborators])}"
            "</nc:collaborators></d:prop></d:set></d:propertyupdate>").encode())

    def albums(self, which: str = "albums") -> dict[str, dict]:
        """Album → its location, newest photo, photos as `<fileid>-<name>`,
        and whom it is shared with (or, in `sharedalbums`, whose it is)."""
        home = f"/remote.php/dav/photos/{q(self.uid)}/{which}/"
        body = propfind_body("nc:location", "nc:last-photo", "nc:collaborators")

        def people(props):
            found = props.get(f"{{{NS['nc']}}}collaborators")
            return sorted([c.findtext("type"), c.findtext("id")]
                          for c in (() if found is None else found))

        def children(url):
            answer = multistatus(self.request("PROPFIND", url, body=body, headers={"Depth": "1"}, ok=(207,))[1])
            top = urllib.parse.unquote(url).rstrip("/")
            return {h.rstrip("/").rsplit("/", 1)[-1]: p for h, p in answer.items() if h.rstrip("/") != top}

        return {name: {"location": prop(props, "nc:location") or "",
                       "last": prop(props, "nc:last-photo"), "people": people(props),
                       "photos": sorted(children(f"{home}{q(name)}/"))}
                for name, props in children(home).items()}

    def objects(self, home: str, collections) -> dict[str, str]:
        """`<collection>/<object>` → its body, over every collection."""
        return {f"{coll}/{uri}": self.request("GET", f"{home}/{coll}/{q(uri)}", ok=(200,))[1].decode()
                for coll in collections for uri in self.object_uris(f"{home}/{coll}")}

    def object_uris(self, collection: str) -> list[str]:
        _, data = self.request("PROPFIND", collection + "/", ok=(207,), headers={"Depth": "1"},
                               body=propfind_body("d:getetag"))
        return sorted(h.rsplit("/", 1)[1] for h in multistatus(data) if not h.endswith("/"))


def theming(base: str) -> dict:
    """What the apps show of the server, the pictures as their hashes; no
    sign-in needed. Addresses of pictures end in a number that is only theirs."""
    def get(url):
        req = urllib.request.Request(url, headers={"OCS-APIRequest": "true"})
        with urllib.request.urlopen(req, timeout=60) as r:
            return r.read()

    data = json.loads(get(f"{base}/ocs/v2.php/cloud/capabilities?format=json"))
    t = data["ocs"]["data"]["capabilities"]["theming"]
    out = {k: v for k, v in t.items() if k.startswith(("color", "background-", "inverted"))}
    out |= {k: t[k] for k in ("name", "slogan", "url", "primaryColor")}
    # Nextcloud answers a colour as it was typed, Enoiko in small letters.
    out = {k: v.lower() if "olor" in k else v for k, v in out.items()}
    for k in ("logo", "background"):
        path = urllib.parse.urlparse(t[k]).path
        out[k] = [path.removeprefix("/index.php"), hashlib.sha256(get(base + path)).hexdigest()]
    return out
