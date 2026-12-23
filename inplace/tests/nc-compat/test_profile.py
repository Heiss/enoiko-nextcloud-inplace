"""An account's profile answers as Nextcloud's does.

Clients show a card at a name (``hovercard``) and a page about a person
(``profile``). Regression it would catch: both were 404, and what someone
had written about themselves on Nextcloud was gone from ``cloud/user``
(decision ``nc-profile.md``). Runs against the reference too; there a
person changes the profile with the login password, on Enoiko through its
own pages (``/api/profile``).
"""

from __future__ import annotations

import base64
import html
import json
import re
import time

import pytest
import requests

OCS = {"OCS-APIRequest": "true"}
SHOWN = {"avatar": "show", "displayname": "show", "email": "show_users_only",
         "phone": "show_users_only", "address": "show_users_only"}


class Person:
    def __init__(self, target, name):
        self.target = target
        self.cred = target["users"][name]
        self.uid = self.cred["login"]
        self.base = target["base_url"]
        self.is_enoiko = target.get("target") == "enoiko"
        self.undo = {}
        self.s = requests.Session()
        self.s.auth = (self.cred["login"], self.cred["app_password"])
        self.s.headers.update(OCS)

    def ocs(self, path, version=2):
        r = self.s.get(f"{self.base}/ocs/v{version}.php/{path}", params={"format": "json"})
        return r.status_code, r.json()["ocs"]["meta"]["statuscode"], r.json()["ocs"]["data"]

    def _api(self, body):
        r = requests.post(f"{self.base}/api/auth/login",
                          json={"username": self.cred["login"], "password": self.cred["password"]})
        assert r.status_code == 200, r.text
        return requests.put(f"{self.base}/api/profile", json={"fields": [body]},
                            headers={"Authorization": f"Bearer {r.json()['access_token']}"})

    def _own(self, key, value):
        s = requests.Session()
        s.auth = (self.cred["login"], self.cred["password"])
        return s.put(f"{self.base}/ocs/v2.php/cloud/users/{self.uid}", headers=OCS,
                     params={"format": "json"}, data={"key": key, "value": value})

    def _change(self, key, undo, send):
        """Nextcloud lets a person change only a few things a minute."""
        self.undo.setdefault(key, undo)
        for _ in range(15):
            status = send().status_code
            if status != 429:
                break
            time.sleep(5)
        return status

    def say(self, field, value):
        before = {"profile_enabled": "1", "timezone": "UTC"}.get(field, "")
        return self._change(("say", field), before, lambda: (
            self._api({"name": field, "value": value}) if self.is_enoiko
            else self._own(field, value)))

    def scope(self, field, scope):
        return self._change(("scope", field), "v2-local", lambda: (
            self._api({"name": field, "scope": scope}) if self.is_enoiko
            else self._own(f"{field}Scope", scope)))

    def show(self, field, visibility):
        return self._change(("show", field), SHOWN.get(field, "show"), lambda: (
            self._api({"name": field, "visibility": visibility}) if self.is_enoiko
            else requests.put(f"{self.base}/ocs/v2.php/profile/{self.uid}",
                              auth=(self.cred["login"], self.cred["password"]), headers=OCS,
                              params={"format": "json"},
                              data={"paramId": field, "visibility": visibility})))


@pytest.fixture
def bob(target):
    person = Person(target, "bob")
    yield person
    for (what, field), before in list(person.undo.items()):
        if (what, field) != ("scope", "email"):
            assert getattr(person, what)(field, before) == 200, (what, field)


def test_a_profile_says_what_its_owner_wrote(target, bob):
    alice = Person(target, "Alice")
    status, code, data = alice.ocs(f"profile/{bob.uid}")
    assert (status, code) == (200, 200)
    assert data["userId"] == bob.uid and data["isUserAvatarVisible"] is True
    assert data["role"] is None and data["biography"] is None
    assert [a["id"] for a in data["actions"]] == ["email"]

    for field, value in (("role", "Baker"), ("biography", "Bread.\nAnd cake."),
                         ("phone", "+49 151 12345678"), ("website", "https://bob.example"),
                         ("twitter", "@bob_t"), ("bluesky", "bob.bsky.social")):
        assert bob.say(field, value) == 200, field
    assert bob.say("timezone", "Asia/Kolkata") == 200
    _, _, data = alice.ocs(f"profile/{bob.uid}")
    assert data["role"] == "Baker" and data["biography"] == "Bread.\nAnd cake."
    assert (data["timezone"], data["timezoneOffset"]) == ("Asia/Kolkata", 19800)
    links = {a["id"]: a for a in data["actions"]}
    assert list(links) == ["email", "phone", "website", "twitter", "bluesky"]
    assert links["phone"]["target"] == "tel:+4915112345678"
    assert links["phone"]["title"] == "Call +4915112345678"
    assert links["website"]["title"] == "Visit https://bob.example"
    assert links["twitter"]["title"] == "View @bob_t on Twitter"
    assert links["bluesky"]["target"] == "https://bsky.app/profile/bob.bsky.social"
    for link in links.values():
        icon = requests.get(link["icon"])
        assert icon.status_code == 200, link["icon"]
        assert icon.headers["Content-Type"].startswith("image/svg+xml")

    # One's own account tells the same, and how far each field travels.
    _, _, me = bob.ocs("cloud/user")
    assert (me["phone"], me["phoneScope"]) == ("+4915112345678", "v2-local")
    assert (me["twitter"], me["role"], me["timezone"]) == ("bob_t", "Baker", "Asia/Kolkata")
    _, _, me = bob.ocs(f"cloud/users/{bob.uid}")
    assert (me["phone"], me["phoneScope"], me["role"]) == ("+4915112345678", "v2-local", "Baker")
    # An administrator reads the fields, not the scopes.
    _, _, seen = Person(target, "admin").ocs(f"cloud/users/{bob.uid}")
    assert seen["role"] == "Baker" and "roleScope" not in seen


def test_what_is_hidden_is_not_told(target, bob):
    alice = Person(target, "Alice")
    assert bob.say("phone", "+4915112345678") == 200
    assert bob.say("website", "https://bob.example") == 200
    assert bob.say("role", "Baker") == 200
    assert bob.scope("phone", "v2-private") == 200
    for field in ("website", "role", "displayname", "avatar", "email"):
        assert bob.show(field, "hide") == 200
    _, _, data = alice.ocs(f"profile/{bob.uid}")
    assert (data["role"], data["displayname"]) == (None, None)
    assert data["isUserAvatarVisible"] is False and data["actions"] == []
    # Private is private to others; hidden is hidden from oneself as well.
    _, _, data = bob.ocs(f"profile/{bob.uid}")
    assert [a["id"] for a in data["actions"]] == ["phone"] and data["role"] is None


def test_the_card_at_a_name(target, bob):
    alice = Person(target, "Alice")
    status, code, data = alice.ocs(f"hovercard/v1/{bob.uid}")
    assert (status, code, data["userId"]) == (200, 200, bob.uid)
    page, clock, mail = data["actions"]
    assert page["title"] == "View profile" and page["appId"] == "profile"
    assert page["hyperlink"].endswith(f"/u/{bob.uid}")
    assert re.fullmatch(r"\d{1,2}:\d\d\u202f[AP]M • same time", clock["title"]), clock
    assert (clock["appId"], clock["hyperlink"]) == ("timezone", "#")
    assert mail["hyperlink"] == f"mailto:{mail['title']}" and mail["appId"] == "email"
    assert bob.say("timezone", "Asia/Kolkata") == 200
    _, _, data = alice.ocs(f"hovercard/v1/{bob.uid}")
    assert data["actions"][1]["title"].endswith("• 5h30m ahead")


def test_cards_and_links_speak_the_readers_language(target, bob):
    """Regression it would catch: they stayed English on a German phone.
    Not all languages, because Nextcloud limits how often one may ask."""
    alice = Person(target, "Alice")
    assert bob.say("timezone", "Asia/Kolkata") == 200
    assert bob.say("website", "https://bob.example") == 200
    assert bob.say("twitter", "@bob_t") == 200

    def ask(path, language):
        r = requests.get(f"{target['base_url']}/ocs/v2.php/{path}/{bob.uid}?format=json", auth=alice.s.auth,
                         headers={"OCS-APIRequest": "true", "Accept-Language": language})
        assert r.status_code == 200, r.text
        return [a["title"] for a in r.json()["ocs"]["data"]["actions"]]

    for language, page, clock in (
        ("de", "Profil ansehen", r"\d\d:\d\d • 5 h30m voraus"),
        ("ar", "عرض الملف الشخصي", r"\d{1,2}:\d\d [صم] • .*5.*30.*"),
        ("ko", None, r"[AP]M \d{1,2}:\d\d • .*5.*30.*"),
        ("fi", None, r"\d{1,2}\.\d\d • .*5.*30.*"),
    ):
        card = ask("hovercard/v1", language)
        assert page in (None, card[0]), language
        assert re.fullmatch(clock, card[1]), (language, card)
    assert ask("profile", "de")[1:] == ["https://bob.example besuchen", "@bob_t auf X anzeigen"]


def test_no_profile_and_nobody(target, bob):
    alice = Person(target, "Alice")
    assert alice.ocs("profile/nobody-here") == (404, 404, None)
    assert alice.ocs("profile/nobody-here", 1) == (200, 404, None)
    assert alice.ocs("hovercard/v1/nobody-here") == (404, 404, [])
    assert bob.say("profile_enabled", "0") == 200
    assert alice.ocs(f"profile/{bob.uid}") == (400, 400, None)
    _, _, data = alice.ocs(f"hovercard/v1/{bob.uid}")
    assert [a["appId"] for a in data["actions"]] == ["timezone", "email"]
    for path in (f"profile/{bob.uid}", f"hovercard/v1/{bob.uid}"):
        r = requests.get(f"{bob.base}/ocs/v2.php/{path}", headers=OCS)
        assert r.status_code == 401


def test_a_value_that_cannot_be_is_refused(target, bob):
    for field, value in (("phone", "12"), ("phone", "015112345678"), ("website", "bob.example"),
                         ("website", "javascript:alert(1)"), ("twitter", "a b"),
                         ("bluesky", "@bob"), ("timezone", "Mars/X"), ("role", "x" * 2049)):
        assert bob.say(field, value) == 400, (field, value)
    assert bob.scope("phone", "zz") == 400
    assert bob.scope("email", "v2-private") == 400


def test_an_app_password_changes_no_profile(target, bob):
    url = f"{bob.base}/ocs/v2.php"
    for r in (
        bob.s.put(f"{url}/cloud/users/{bob.uid}?format=json", data={"key": "role", "value": "x"}),
        bob.s.put(f"{url}/profile/{bob.uid}?format=json",
                  data={"paramId": "role", "visibility": "hide"}),
    ):
        assert r.status_code == 403
        assert r.json()["ocs"]["meta"]["message"] == "Password confirmation is required"


def test_the_fields_an_account_has(target, bob):
    _, code, fields = bob.ocs("cloud/user/fields")
    assert code == 200
    assert {"phone", "headline", "bluesky", "additional_mail"} <= set(fields)
    assert bob.ocs(f"cloud/user/fields/{bob.uid}")[2] == fields


def test_an_administrator_changes_a_profile(target, bob):
    cred = target["users"]["admin"]
    s = requests.Session()
    s.auth = (cred["login"], cred["password"])
    s.headers.update(OCS)

    bob.undo["say", "role"] = ""

    def put(key, value):
        r = s.put(f"{bob.base}/ocs/v2.php/cloud/users/{bob.uid}", params={"format": "json"},
                  data={"key": key, "value": value})
        return r.json()["ocs"]["meta"]["statuscode"]

    assert put("role", "Chef") == 200
    assert put("phone", "abc") == 101
    # How far it travels only the person decides.
    assert put("roleScope", "v2-local") == 113
    assert bob.ocs("cloud/user")[2]["role"] == "Chef"


def _visit(person, uid):
    """What the profile page tells someone who is not signed in: the page
    brings it along on Nextcloud and fetches it on Enoiko. ``None`` when
    there is nothing to see."""
    if person.is_enoiko:
        r = requests.get(f"{person.base}/api/public-profile/{uid}")
        assert r.status_code in (200, 404), r.text
        if r.status_code == 404:
            return None
        d = r.json()
        return {"name": d["display_name"], "role": d["role"],
                "links": [x["id"] for x in d["links"]]}
    r = requests.get(f"{person.base}/u/{uid}", allow_redirects=False)
    assert r.status_code == 200
    state = re.search(r'id="initial-state-profile-profileParameters" value="([^"]*)"', r.text)
    d = json.loads(base64.b64decode(html.unescape(state[1]))) if state else {}
    if not d:
        return None
    return {"name": d["displayname"], "role": d["role"], "links": [a["id"] for a in d["actions"]]}


def test_a_visitor_sees_what_is_for_everyone(target, bob):
    """Without a sign-in only ``show`` counts. Regression it would catch: an
    address or phone number for "people with an account" on the open page."""
    assert bob.say("role", "Baker") == 200
    assert bob.say("phone", "+4915112345678") == 200
    assert bob.say("website", "https://bob.example") == 200
    # Address and phone start as "people with an account".
    seen = _visit(bob, bob.uid)
    assert seen == {"name": seen["name"], "role": "Baker", "links": ["website"]} and seen["name"]
    assert bob.show("phone", "show") == 200
    assert bob.show("role", "show_users_only") == 200
    assert bob.show("website", "hide") == 200
    assert bob.show("displayname", "hide") == 200
    assert _visit(bob, bob.uid) == {"name": None, "role": None, "links": ["phone"]}
    assert bob.scope("phone", "v2-private") == 200
    assert _visit(bob, bob.uid)["links"] == []
    # No page looks like no account.
    assert bob.say("profile_enabled", "0") == 200
    assert _visit(bob, bob.uid) is None and _visit(bob, "nobody-here") is None
