"""Calendar programs find people and groups by name, like on Nextcloud.

Regression it would catch: ``405`` on ``principal-property-search``, so that
no name was offered when somebody is invited to an event. Runs against the
reference too.
"""

from __future__ import annotations

import re

import pytest
import requests

NS = ('xmlns:d="DAV:" xmlns:s="http://sabredav.org/ns" '
      'xmlns:c="urn:ietf:params:xml:ns:caldav"')
NAME, MAIL = "<d:displayname/>", "<s:email-address/>"
ALL = "<d:apply-to-principal-collection-set/>"
GROUP = "Gardeners"


@pytest.fixture(autouse=True, scope="module")
def group(target):
    """A group that only these tests have."""
    cred = target["users"]["admin"]
    api = dict(auth=(cred["login"], cred["password"]), headers={"OCS-APIRequest": "true"})
    groups = f"{target['base_url']}/ocs/v2.php/cloud/groups"
    requests.post(groups, data={"groupid": GROUP}, **api)
    yield
    requests.delete(f"{groups}/{GROUP}", **api)


@pytest.fixture
def report(target):
    cred = target["users"]["Alice"]
    s = requests.Session()
    s.auth = (cred["login"], cred["app_password"])

    def call(body, at="", depth="0", method="REPORT"):
        s.cookies.clear()
        return s.request(method, f"{target['base_url']}/remote.php/dav/{at}", data=body,
                         headers={"Depth": depth, "Content-Type": "application/xml"})

    return call


def _search(*terms, more="", test=""):
    parts = "".join(f"<d:property-search><d:prop>{p}</d:prop><d:match>{t}</d:match>"
                    "</d:property-search>" for p, t in terms)
    return (f"<d:principal-property-search {NS} {test}>{more}{parts}<d:prop><d:displayname/>"
            "<c:calendar-user-type/><s:email-address/></d:prop></d:principal-property-search>")


def _found(r):
    assert r.status_code == 207, r.text
    return re.findall(r"<d:response><d:href>/remote.php/dav/principals/([^<]*)/</d:href>", r.text)


@pytest.mark.parametrize("terms, at, more, test, found", [
    ([(NAME, "ali")], "", ALL, "", ["users/Alice"]),
    ([(NAME, "UPPERC")], "", ALL, "", ["users/Alice"]),
    ([(NAME, "gardeners")], "", ALL, "", ["groups/Gardeners"]),
    ([(NAME, "nobody-has-it")], "", ALL, "", []),
    ([(NAME, "bob")], "", "", "", []),
    ([(NAME, "bob")], "principals/users/", "", "", ["users/bob"]),
    ([(NAME, "gardeners")], "principals/users/", "", "", []),
    ([(NAME, "gardeners")], "principals/groups/", "", "", ["groups/Gardeners"]),
    ([(MAIL, "BOB@example.com")], "", ALL, "", ["users/bob"]),
    ([(MAIL, "bob@")], "", ALL, "", []),
    ([("<c:calendar-user-address-set/>", "mailto:bob@example.com")], "", ALL, "", []),
    ([(NAME, "ali"), (MAIL, "bob@example.com")], "", ALL, "", []),
    ([(NAME, "ali"), (MAIL, "bob@example.com")], "", ALL, 'test="anyof"',
     ["users/Alice", "users/bob"]),
])
def test_who_is_found(report, terms, at, more, test, found):
    assert sorted(_found(report(_search(*terms, more=more, test=test), at))) == found


def test_what_is_said_of_them(report):
    text = report(_search((NAME, "Alice Upper"), more=ALL)).text
    for part in ("<d:displayname>Alice Uppercase<", ">INDIVIDUAL<", ">alice@example.com<"):
        assert part in text
    assert ">GROUP<" in report(_search((NAME, "gardeners"), more=ALL)).text


def test_what_is_refused(report):
    assert report(_search((NAME, ""), more=ALL)).status_code == 400
    assert report(_search((NAME, "ali"), more=ALL), depth="1").status_code == 400


def test_how_to_search(report):
    r = report(f"<d:principal-search-property-set {NS}/>")
    assert r.status_code == 200
    assert "displayname" in r.text and "email-address" in r.text
    r = report(f"<d:propfind {NS}><d:prop><d:principal-collection-set/><s:email-address/></d:prop>"
               "</d:propfind>", "principals/users/Alice/", method="PROPFIND")
    for part in ("/remote.php/dav/principals/users/<", "/remote.php/dav/principals/groups/<",
                 ">alice@example.com<"):
        assert part in r.text
