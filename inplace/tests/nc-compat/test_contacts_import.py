"""Import contacts from a ``.vcf`` file, the Contacts app's OCS call
(decision ``nc-contacts-import.md``).

Regression it would catch: the desktop client offers "Import contacts"
on vCard files when the capabilities carry ``client_integration``; upstream
Enoiko advertised nothing and had no such call, so the menu entry was
gone after the move. Pinned on both targets: the refusals in Nextcloud's
order and words, which cards are imported and which skipped, and the
tooltip.
"""

from __future__ import annotations

import re
import uuid

import requests

OCS = {"OCS-APIRequest": "true"}
J = {"format": "json"}
IMPORT = "/ocs/v2.php/apps/contacts/api/v1/import"


def _session(target, uid="Alice"):
    cred = target["users"][uid]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    s.headers.update(OCS)
    return s


def _put(s, base, uid, name, body, ctype="text/vcard"):
    r = s.put(f"{base}/remote.php/dav/files/{uid}/{name}", data=body, headers={"Content-Type": ctype})
    assert r.status_code == 201, r.text
    return int(re.match(r"0*(\d+)", r.headers["OC-FileId"]).group(1))


def test_capability_names_the_import(target):
    s = _session(target)
    r = s.get(f"{target['base_url']}/ocs/v2.php/cloud/capabilities", params=J)
    menu = r.json()["ocs"]["data"]["capabilities"]["client_integration"]["contacts"]
    assert menu["context-menu"] == [{
        "name": "Import contacts",
        "url": "/ocs/v2.php/apps/contacts/api/v1/import/{fileId}",
        "method": "POST",
        "mimetype_filters": "text/vcard",
    }]


def test_import_contacts(target):
    base, uid = target["base_url"], target["users"]["Alice"]["login"]
    s = _session(target)
    tag = uuid.uuid4().hex[:8]
    cards = (f"BEGIN:VCARD\r\nVERSION:3.0\r\nUID:imp-{tag}\r\nFN:Ada {tag}\r\nN:{tag};Ada;;;\r\n"
             f"EMAIL:ada-{tag}@example.org\r\nEND:VCARD\r\n"
             f"BEGIN:VCARD\nVERSION:3.0\nFN:No Uid\nN:Uid;No;;;\nEND:VCARD\n")
    vcf = _put(s, base, uid, f"people-{tag}.vcf", cards)
    txt = _put(s, base, uid, f"people-{tag}.txt", "BEGIN:VCARD\nEND:VCARD\n", "text/plain")
    r = s.request("MKCOL", f"{base}/remote.php/dav/files/{uid}/dir-{tag}")
    assert r.status_code == 201
    r = s.request("PROPFIND", f"{base}/remote.php/dav/files/{uid}/dir-{tag}", headers={"Depth": "0"},
                  data='<d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">'
                       '<d:prop><oc:fileid/></d:prop></d:propfind>')
    folder = int(re.search(r"fileid>(\d+)<", r.text).group(1))
    try:
        def call(fid, **params):
            r = s.post(f"{base}{IMPORT}/{fid}", params={**J, **params})
            return r.status_code, r.json()["ocs"]["data"]

        # The address book is looked up before the file.
        assert call(txt, addressBookUri="nope") == (404, "Address book not found")
        assert call(999999999) == (404, "File not found")
        assert call(folder) == (400, "Not a file")
        assert call(txt) == (400, "Not a vCard file")

        assert call(vcf) == (200, {"version": 0.1,
                                   "tooltip": "Imported 1 contact (skipped 1 contact)"})
        # Its UID is in the book now.
        assert call(vcf) == (200, {"version": 0.1,
                                   "tooltip": "Imported 0 contacts (skipped 2 contacts)"})
        r = s.request("REPORT", f"{base}/remote.php/dav/addressbooks/users/{uid}/contacts/",
                      headers={"Depth": "1", "Content-Type": "application/xml"},
                      data='<c:addressbook-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:carddav">'
                           '<d:prop><c:address-data/></d:prop><c:filter><c:prop-filter name="UID">'
                           f'<c:text-match match-type="equals">imp-{tag}</c:text-match>'
                           '</c:prop-filter></c:filter></c:addressbook-query>')
        assert r.status_code == 207 and f"ada-{tag}@example.org" in r.text, r.text
        hrefs = re.findall(r"<d:href>([^<]+\.vcf)</d:href>", r.text)
        for h in hrefs:
            s.delete(f"{base}{h}")
    finally:
        for name in (f"people-{tag}.vcf", f"people-{tag}.txt", f"dir-{tag}"):
            s.delete(f"{base}/remote.php/dav/files/{uid}/{name}")
