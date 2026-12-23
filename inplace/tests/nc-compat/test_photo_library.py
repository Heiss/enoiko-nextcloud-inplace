"""What Enoiko's photo page shows: this day in earlier years, the folders
chosen for it, and not what was put away.

Would catch: a photo put away that comes back as its own copy or on the map;
a choice of folders that forgets those inside them; and someone who puts away
or chooses what they may not see. Only Enoiko has these pages, so nothing
here runs against the reference (decision ``photo-library.md``).
"""

from __future__ import annotations

import datetime as dt
import time
import uuid

import pytest
import requests

from test_photo_albums import _session
from test_photo_facts import _jpeg
from test_photo_places import _photo
from test_share_mounts import _token

# Yesterday: a file from the future is refused.
NOON = (dt.datetime.now(dt.timezone.utc) - dt.timedelta(days=1)).replace(
    hour=12, minute=0, second=0, microsecond=0)


def _ago(years):
    day = 28 if (NOON.month, NOON.day) == (2, 29) else NOON.day
    return NOON.replace(year=NOON.year - years, day=day)


@pytest.fixture()
def library(target):
    if target["target"] != "enoiko":
        pytest.skip("Enoiko's own page")
    dav, files, _ = _session(target, "bob")
    top = f"library-{uuid.uuid4().hex[:8]}"
    base, headers = target["base_url"], _token(target, "bob")
    assert dav.request("MKCOL", f"{files}/{top}").status_code == 201

    class Library:
        def __init__(self):
            self.ids = {}

        def folder(self, path):
            assert dav.request("MKCOL", f"{files}/{top}/{path}").status_code == 201

        def put(self, path, when=NOON, data=None):
            """A picture of ``when``, one of a kind unless ``data`` is given."""
            data = data or _jpeg(uuid.uuid4().hex.encode())
            r = dav.put(f"{files}/{top}/{path}", data=data,
                        headers={"X-OC-Mtime": str(int(when.timestamp()))})
            assert r.status_code == 201, r.text
            for f in self.timeline():
                if f["name"] == path.rsplit("/", 1)[-1]:
                    self.ids[path] = f["id"]
            return data

        def timeline(self):
            r = requests.get(f"{base}/api/photos/resources?limit=200", headers=headers)
            assert r.status_code == 200, r.text
            return [i["resource"] for i in r.json()["items"]]

        def shown(self):
            """Which of this test's photos the page shows."""
            seen = {f["id"] for f in self.timeline()}
            return {path for path, i in self.ids.items() if i in seen}

        def get(self, path):
            r = requests.get(f"{base}/api/photos/{path}", headers=headers)
            assert r.status_code == 200, r.text
            return r.json()

        def archive(self, *ids, archived=True, who=headers):
            return requests.post(f"{base}/api/photos/archive", headers=who,
                                 json={"file_ids": list(ids), "archived": archived}).status_code

        def choose(self, *ids, who=headers):
            return requests.put(f"{base}/api/photos/folders", headers=who,
                                json={"folder_ids": list(ids)}).status_code

        def folder_id(self, path):
            r = requests.get(f"{base}/api/nextcloud/files", params={"dir": f"/{top}/{path}"},
                             headers=headers)
            return r.json()["folder_id"]

    lib = Library()
    yield lib
    lib.choose()
    dav.delete(f"{files}/{top}")


def test_this_day_in_earlier_years(library):
    # The week around the day, as Nextcloud's "On this day" asks for it.
    library.put("last-year.jpg", _ago(1))
    library.put("three-days.jpg", _ago(2) + dt.timedelta(days=3))
    library.put("four-days.jpg", _ago(2) + dt.timedelta(days=4))
    library.put("today.jpg")

    years = library.get(f"on-this-day?date={NOON.date()}")
    mine = {y["years_ago"]: {p for p, i in library.ids.items() if i in y["file_ids"]} for y in years}
    assert {k: v for k, v in mine.items() if v} == {1: {"last-year.jpg"}, 2: {"three-days.jpg"}}

    assert library.archive(library.ids["last-year.jpg"]) == 204
    years = library.get(f"on-this-day?date={NOON.date()}")
    assert not any(library.ids["last-year.jpg"] in y["file_ids"] for y in years)


def test_a_photo_put_away_stays_away_with_its_copies(library):
    data = library.put("one.jpg")
    library.put("other.jpg")
    first = library.ids["one.jpg"]
    assert library.archive(first) == 204
    assert library.archive(first) == 204
    assert library.shown() == {"other.jpg"}
    assert first in library.get("archive")
    assert first not in library.get("archive?offset=500")

    # The same picture again does not take its place.
    library.put("copy.jpg", data=data)
    assert "copy.jpg" not in {f["name"] for f in library.timeline()}

    assert library.archive(first, archived=False) == 204
    assert first not in library.get("archive")
    assert {"one.jpg", "copy.jpg"} & {f["name"] for f in library.timeline()}


def test_the_map_leaves_it_out(library):
    def there():
        return sum(c["count"] for c in library.get("geo?bbox=2,48,3,49&zoom=12"))

    before = there()
    library.put("paris.jpg", data=_photo((48.8566, 2.3522), uuid.uuid4().hex))
    # The place is read from the picture in the background.
    deadline = time.monotonic() + 15
    while there() == before and time.monotonic() < deadline:
        time.sleep(0.3)
    assert there() == before + 1
    assert library.archive(library.ids["paris.jpg"]) == 204
    assert there() == before


def test_only_the_chosen_folders_and_those_inside(library):
    for f in ("camera", "camera/2026", "chat"):
        library.folder(f)
    for p in ("camera/a.jpg", "camera/2026/b.jpg", "chat/c.jpg", "d.jpg"):
        library.put(p)
    assert library.choose(library.folder_id("camera")) == 200
    assert library.shown() == {"camera/a.jpg", "camera/2026/b.jpg"}
    assert [f["name"] for f in library.get("folders")] == ["camera"]
    assert library.choose(library.folder_id("camera/2026"), library.folder_id("chat")) == 200
    assert library.shown() == {"camera/2026/b.jpg", "chat/c.jpg"}
    assert library.choose() == 200
    assert library.shown() == set(library.ids)


def test_nothing_the_caller_may_not_see(library, target):
    library.folder("private")
    library.put("mine.jpg")
    alice = _token(target, "Alice")
    assert library.archive(library.ids["mine.jpg"], who=alice) == 404
    assert library.choose(library.folder_id("private"), who=alice) == 404
    # Only for whoever put it away.
    assert library.archive(library.ids["mine.jpg"]) == 204
    r = requests.get(f"{target['base_url']}/api/photos/archive", headers=alice)
    assert library.ids["mine.jpg"] not in r.json()
    assert library.archive(*[str(uuid.uuid4()) for _ in range(1001)]) == 400
    assert library.choose(*[str(uuid.uuid4()) for _ in range(51)]) == 400
