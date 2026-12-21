"""Reduce an HTTP response to the part a Nextcloud client depends on.

Two servers never answer byte-identically: ETags, file ids, timestamps and
the host differ on every run. What a client depends on is the *shape*: the
status code, which properties come back under which status, the resource
types, the hrefs it will request next, the OCS keys it reads. This module
keeps exactly that and replaces everything run-specific with a placeholder,
so a recorded Nextcloud answer and a live Enoiko answer can be compared
with ``==`` and shown as a readable diff.

The rule for what counts as volatile is deliberately a short, named list
(``VOLATILE_PROPS``, ``VOLATILE_JSON_KEYS``). A property that is not on it is
compared by value — widening the list hides differences, so every entry
needs a reason a client does not care about the value.
"""

from __future__ import annotations

import json
import re
import xml.etree.ElementTree as ET
from urllib.parse import unquote, urlsplit

DAV = "{DAV:}"
OC = "{http://owncloud.org/ns}"
NC = "{http://nextcloud.org/ns}"
CS = "{http://calendarserver.org/ns/}"
CAL = "{urn:ietf:params:xml:ns:caldav}"
CARD = "{urn:ietf:params:xml:ns:carddav}"

# Values that differ per run on ANY correct server. Presence and status are
# still compared; only the value is masked.
VOLATILE_PROPS = {
    DAV + "getetag",            # opaque by RFC 4918
    DAV + "getlastmodified",    # wall clock
    DAV + "creationdate",       # wall clock
    DAV + "sync-token",         # opaque, server-local counter
    DAV + "quota-available-bytes",  # depends on host disk
    DAV + "quota-used-bytes",       # sum over the account, grows with every scenario
    OC + "fileid",              # server-local id
    OC + "id",                  # fileid + instance id
    OC + "checksums",           # algorithm set is compared via presence only
    NC + "upload_time",
    NC + "creation_time",
    NC + "last_activity",
    NC + "metadata_etag",
    NC + "trashbin-deletion-time",
    CS + "getctag",             # opaque
    "{http://sabredav.org/ns}sync-token",
}

# OCS / JSON keys whose values are per-instance or per-run.
VOLATILE_JSON_KEYS = {
    "id", "token", "poll", "etag", "mtime", "stime", "expiration",
    "version", "versionstring", "installed", "lastLogin", "last_login",
    "quota", "free", "used", "total", "relative", "storage_id", "storage",
    "item_source", "file_source", "file_parent", "parent", "file_target",
    "share_with_link", "url", "modified", "created", "lastmod", "date",
    "backgroundColor", "color",
}

# Run-specific fragments inside hrefs and string values.
_HREF_RULES = [
    (re.compile(r"\.d\d{6,}"), ".d<deleted-at>"),             # trashbin item suffix
    (re.compile(r"/versions/\d+"), "/versions/<fileid>"),
    (re.compile(r"/versions/<fileid>/\d+"), "/versions/<fileid>/<version>"),
    (re.compile(r"/uploads/([^/]+)/[^/]+"), r"/uploads/\1/<transfer>"),
    (re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}"), "<uuid>"),
]


def norm_href(href: str) -> str:
    """Path only, percent-decoded, with run-specific fragments masked."""
    path = unquote(urlsplit(href).path or href)
    for rx, repl in _HREF_RULES:
        path = rx.sub(repl, path)
    return path


def _element(el: ET.Element) -> object:
    """An XML element as nested data: text, or a sorted list of children."""
    children = list(el)
    if not children:
        text = (el.text or "").strip()
        if el.tag == DAV + "href":
            return {"href": norm_href(text)}
        return text
    # Lists, not tuples: the golden side is read back from JSON, where a
    # tuple becomes a list, and `[a, b] != (a, b)` would fail an otherwise
    # identical answer without printing any diff.
    return {"children": sorted([_tag(c), json.dumps(_element(c), sort_keys=True)] for c in children)}


def _tag(el: ET.Element) -> str:
    return el.tag


def _status_code(text: str) -> int:
    m = re.search(r"\s(\d{3})\s", f" {text} ")
    return int(m.group(1)) if m else 0


def multistatus(body: bytes) -> dict:
    """RFC 4918 multistatus → {href: {prop: {status, value}}}."""
    root = ET.fromstring(body)
    out: dict[str, dict] = {}
    for resp in root.findall(DAV + "response"):
        href = norm_href(resp.findtext(DAV + "href", default=""))
        props: dict[str, dict] = {}
        whole = resp.findtext(DAV + "status")
        if whole:
            props["<response-status>"] = {"status": _status_code(whole)}
        for ps in resp.findall(DAV + "propstat"):
            status = _status_code(ps.findtext(DAV + "status", default=""))
            prop = ps.find(DAV + "prop")
            for p in list(prop) if prop is not None else []:
                if p.tag in VOLATILE_PROPS:
                    value = "<volatile>" if (p.text or len(p)) else ""
                else:
                    value = _element(p)
                props[p.tag] = {"status": status, "value": value}
        # A folder's oc:size is the sum of everything below it, which other
        # scenarios change. A file's oc:size is its length and is compared.
        rtype = props.get(DAV + "resourcetype", {}).get("value")
        if isinstance(rtype, dict) and any(t == DAV + "collection" for t, _ in rtype["children"]):
            if props.get(OC + "size", {}).get("value"):
                props[OC + "size"]["value"] = "<volatile>"
        out[href] = dict(sorted(props.items()))
    return dict(sorted(out.items()))


def json_shape(value, exact: bool = False, key: str | None = None):
    """JSON → structure with volatile values masked.

    With ``exact`` False (the default for OCS payloads) a scalar becomes its
    type name: a client reads the key and the type; the value is instance
    configuration. Scenarios list the paths whose value IS the contract in
    ``exact_paths``.
    """
    if key in VOLATILE_JSON_KEYS and not isinstance(value, (dict, list)):
        return f"<volatile:{type(value).__name__}>"
    if isinstance(value, dict):
        return {k: json_shape(v, exact, k) for k, v in sorted(value.items())}
    if isinstance(value, list):
        items = [json_shape(v, exact) for v in value]
        # A list of homogeneous objects is compared as its element shapes,
        # deduplicated: one share vs. two shares is fixture data, not shape.
        uniq = sorted({json.dumps(i, sort_keys=True) for i in items})
        return [json.loads(i) for i in uniq]
    if exact:
        return value
    return f"<{type(value).__name__}>"


def pick(data, path: str):
    cur = data
    for part in path.split("."):
        if isinstance(cur, list):
            cur = cur[int(part)] if part.isdigit() and int(part) < len(cur) else None
        elif isinstance(cur, dict):
            cur = cur.get(part)
        else:
            return None
    return cur


def norm_header(name: str, value: str | None, base_url: str) -> str | None:
    if value is None:
        return None
    if name.lower() == "location":
        return norm_href(value.replace(base_url, ""))
    if name.lower() == "content-type":
        return value.split(";")[0].strip().lower()
    if name.lower() == "dav":
        return ", ".join(sorted(v.strip() for v in value.split(",")))
    if name.lower() in ("oc-etag", "etag", "oc-fileid", "x-request-id", "date"):
        return "<present>"
    return value


# ── Comparison ───────────────────────────────────────────────────────────────
#
# Clients read what they asked for and ignore the rest, so the comparison is
# asymmetric. Enoiko's answer is PROJECTED onto Nextcloud's before the diff:
#
# * a prop Nextcloud does not mention at all was not requested (Nextcloud
#   answers every requested prop, with 200 or 404) → dropped;
# * a prop Nextcloud answers 404 and Enoiko answers 200 is MORE information
#   than the reference → tolerated, listed as a note;
# * a prop Nextcloud answers 404 and Enoiko leaves out of the response is
#   read the same way by every client ("not there") → tolerated, listed as
#   a note (RFC 4918 wants the 404 propstat; litmus `props` checks that);
# * a JSON object key Nextcloud does not have → dropped.
#
# Everything else must be equal: the set of hrefs, every prop Nextcloud
# answers 200 (status and value), a 404 Enoiko answers some other way than
# 200, every JSON key Nextcloud has, status codes and compared headers.


def _project_multistatus(exp: dict, act: dict, notes: list[str]) -> dict:
    out = {}
    for href, aprops in act.items():
        eprops = exp.get(href)
        if eprops is None:
            out[href] = aprops  # an extra resource is a real difference
            continue
        kept = {}
        for name, a in aprops.items():
            e = eprops.get(name)
            if e is None:
                continue
            if e.get("status") == 404 and a.get("status") == 200:
                notes.append(f"{href} {name}: Nextcloud 404, Enoiko 200 {a.get('value')!r}")
                kept[name] = e
                continue
            kept[name] = a
        for name, e in eprops.items():
            if name not in kept and e.get("status") == 404:
                notes.append(f"{href} {name}: Nextcloud 404, Enoiko omits it")
                kept[name] = e
        out[href] = dict(sorted(kept.items()))
    return out


def _project_json(exp, act):
    if isinstance(exp, dict) and isinstance(act, dict):
        return {k: _project_json(exp[k], v) for k, v in act.items() if k in exp}
    return act


def project(expected: list[dict], actual: list[dict]) -> tuple[list[dict], list[str]]:
    """Enoiko's captures, reduced to what Nextcloud's captures can be compared on."""
    notes: list[str] = []
    out = []
    for i, a in enumerate(actual):
        e = expected[i] if i < len(expected) else {}
        a = dict(a)
        eb, ab = e.get("body"), a.get("body")
        if isinstance(eb, dict) and isinstance(ab, dict):
            if "shape" in eb and "shape" in ab:
                ab = {**ab, "shape": _project_json(eb["shape"], ab["shape"])}
            elif "shape" not in eb and "shape" not in ab:
                ab = _project_multistatus(eb, ab, notes)
            a["body"] = ab
        out.append(a)
    return out, notes
