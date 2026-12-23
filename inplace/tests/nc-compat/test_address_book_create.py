"""An address book is made where a client asks for one.

Regression it would catch: 404 for the extended ``MKCOL`` that DAVx5 and
the Contacts app send, so that only the default book could be used. Runs
against the reference too.
"""

from __future__ import annotations

import uuid
import xml.etree.ElementTree as ET

import pytest
import requests

CARD = "urn:ietf:params:xml:ns:carddav"
PROPS = ('<d:propfind xmlns:d="DAV:" xmlns:card="%s"><d:prop><d:displayname/>'
         "<card:addressbook-description/></d:prop></d:propfind>" % CARD)


def _mkcol(kind="<card:addressbook/>", name="<d:displayname>Büro</d:displayname>"):
    return (f'<d:mkcol xmlns:d="DAV:" xmlns:card="{CARD}"><d:set><d:prop>'
            f"<d:resourcetype><d:collection/>{kind}</d:resourcetype>{name}"
            "<card:addressbook-description>text</card:addressbook-description>"
            "</d:prop></d:set></d:mkcol>").encode()


@pytest.fixture
def book(target):
    cred = target["users"]["Alice"]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])
    s.headers["Content-Type"] = "application/xml"
    s.home = f"{target['base_url']}/remote.php/dav/addressbooks/users/Alice"
    s.name = f"book-{uuid.uuid4().hex[:8]}"
    s.url = f"{s.home}/{s.name}"
    yield s
    s.delete(s.url)


def _shown(s):
    root = ET.fromstring(s.request("PROPFIND", s.url, data=PROPS, headers={"Depth": "0"}).content)
    return (root.findtext(".//{DAV:}displayname"),
            root.findtext(".//{%s}addressbook-description" % CARD))


def test_a_new_book(book):
    assert book.request("MKCOL", f"{book.url}/", data=_mkcol()).status_code == 201
    assert _shown(book) == ("Büro", "text")
    card = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:c1\r\nFN:Ann\r\nEND:VCARD\r\n"
    r = book.put(f"{book.url}/c1.vcf", data=card, headers={"Content-Type": "text/vcard"})
    assert r.status_code == 201
    assert "FN:Ann" in book.get(f"{book.url}/c1.vcf").text
    assert book.request("MKCOL", book.url, data=_mkcol()).status_code == 405
    assert book.request("MKCOL", f"{book.url}/below", data=_mkcol()).status_code == 403
    assert book.delete(book.url).status_code == 204
    assert book.request("PROPFIND", book.url).status_code == 404


def test_without_a_name(book):
    assert book.request("MKCOL", book.url, data=_mkcol(name="")).status_code == 201
    assert _shown(book)[0] == book.name


def test_not_an_address_book(book):
    assert book.request("MKCOL", book.url, data=_mkcol(kind="")).status_code == 403
    assert book.request("MKCOL", book.url).status_code == 403


def test_nobody_elses(book):
    url = book.url.replace("/Alice/", "/bob/")
    assert book.request("MKCOL", url, data=_mkcol()).status_code in (403, 404)
