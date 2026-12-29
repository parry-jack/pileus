"""Moving, favorites, captions, locations, deleting, and partial failures."""

import base64
import pickle
import plistlib
from datetime import UTC, datetime

import pytest

import pileus as ic

NOWHERE = ic.PhotoId("x", "m-x")


def test_favorites_and_deleting(fake, personal):
    ids = [fake.photo(f"{n}.JPG") for n in range(3)]
    assert personal.set_favorite(ids[:2]) is None
    assert [photo.is_favorite for photo in personal.photos(ids).values()] == [True, True, False]
    personal.set_favorite(iter(ids), favorite=False)
    assert not any(photo.is_favorite for photo in personal.photos(ids).values())
    personal.delete(ids[:1])
    personal.delete(ids[:1])
    assert personal.photo(ids[0]) is None
    assert fake.photos() == ["1.JPG", "2.JPG"]
    personal.delete([])


def test_captions(fake, personal):
    ids = [fake.photo(f"{n}.JPG") for n in range(3)]
    assert personal.set_captions({ids[0]: "On the beach 🏖", ids[1]: "Käfer"}) is None
    assert [photo.caption for photo in personal.photos(ids).values()] == ["On the beach 🏖", "Käfer", None]
    personal.set_captions({ids[0]: ""})
    assert fake.state["libraries"][fake.personal]["captions"] == {"1.JPG": "Käfer"}
    personal.set_captions({})
    with pytest.raises(TypeError):
        personal.set_captions({ids[0]: None})
    with pytest.raises(TypeError, match="PhotoId"):
        personal.set_captions({"0.JPG": "text"})


def test_locations(fake, personal):
    ids = [fake.photo(f"{n}.JPG") for n in range(2)]
    sydney = ic.Location(latitude=-33.8568, longitude=151.2153)
    assert personal.set_locations({ids[0]: sydney, ids[1]: None}) is None
    assert [photo.location for photo in personal.photos(ids).values()] == [sydney, None]
    personal.set_locations({ids[0]: None})
    assert personal.photo(ids[0]).location is None
    with pytest.raises(ValueError, match="out of range"):
        personal.set_locations({ids[0]: ic.Location(latitude=91, longitude=0)})
    with pytest.raises(ic.PartialError):
        personal.set_locations({ids[0]: sydney, NOWHERE: sydney})
    assert personal.photo(ids[0]).location == sydney


def test_a_location_is_a_property_list(fake, personal):
    photo_id = fake.photo("0.JPG")
    personal.set_locations({photo_id: ic.Location(latitude=1.5, longitude=-2.25)})
    entries = plistlib.loads(base64.b64decode(fake.record("0.JPG")["locationEnc"]["value"]))
    taken = personal.photo(photo_id).captured_at.astimezone(UTC).replace(tzinfo=None)
    others = dict.fromkeys(["alt", "course", "horzAcc", "speed", "vertAcc"], 0.0)
    assert entries == {"lat": 1.5, "lon": -2.25, "timestamp": taken, **others}

    entries = {"lat": 10.0, "lon": 20.0, "alt": 5.0, "timestamp": datetime(2026, 5, 28)}  # noqa: DTZ001
    value = base64.b64encode(plistlib.dumps(entries, fmt=plistlib.FMT_BINARY)).decode()
    fields = {"locationEnc": {"value": value, "type": "ENCRYPTED_BYTES"}}
    fake.ask("change", {"library": fake.personal, "name": "0.JPG", "fields": fields})
    assert personal.photo(photo_id).location == ic.Location(latitude=10.0, longitude=20.0)


def test_move(fake, personal, shared):
    ids = [fake.photo(f"{n}.JPG") for n in range(3)]
    fake.photo("0.JPG", b"raw", file="raw")
    personal.move(ids[:2], to=shared)
    personal.move(ids[:2], to=shared)
    assert fake.photos() == ["2.JPG"]
    assert shared.photo(ids[0]).raw.size == 3
    shared.move(ids[:1], to=personal)
    assert fake.photos(fake.shared) == ["1.JPG"]
    for other in (personal,):
        with pytest.raises(ValueError, match="other library"):
            personal.move(ids, to=other)
    with pytest.raises((TypeError, AttributeError)):
        personal.move(ids, to="SharedSync-1")


@pytest.mark.parametrize("call", ["move", "set_favorite", "delete"])
def test_some_fail(fake, personal, shared, call):
    ids = [fake.photo(f"{n}.JPG") for n in range(3)]
    fake.switch(refused_records={"1.JPG": "ACCESS_DENIED", "m-1.JPG": "ACCESS_DENIED"})
    options = {"to": shared} if call == "move" else {}
    with pytest.raises(ic.PartialError) as caught:
        getattr(personal, call)([ids[0], NOWHERE, ids[1], ids[2], ids[0]], **options)
    error = caught.value
    assert error.succeeded == (ids[0], ids[2], ids[0])
    assert list(error.failed) == [NOWHERE, ids[1]]
    assert isinstance(error.failed[NOWHERE], ic.NotFoundError)
    assert isinstance(error.failed[ids[1]], ic.PermissionDeniedError)
    assert error.__cause__ is error.failed[NOWHERE]
    assert "2 of 4" in str(error)
    again = pickle.loads(pickle.dumps(error))
    assert (again.succeeded, list(again.failed), str(again)) == (error.succeeded, list(error.failed), str(error))


def test_all_fail_for_the_same_reason(fake, personal):
    with pytest.raises(ic.NotFoundError) as caught:
        personal.set_favorite([NOWHERE, ic.PhotoId("y", "m-y")])
    assert caught.value.operation == "set favorites"


def test_whether_it_is_worth_to_try_again():
    first, second = ic.PhotoId("a", "m-a"), ic.PhotoId("b", "m-b")
    busy = ic.PartialError(failed={first: ic.BusyError(), second: ic.UnreachableError()})
    assert busy.is_temporary
    assert not ic.PartialError(failed={first: ic.BusyError(), second: ic.NotFoundError()}).is_temporary


def test_all_fail_for_different_reasons(fake, personal):
    photo_id = fake.photo("a.JPG")
    fake.switch(refused_records={"a.JPG": "ACCESS_DENIED"})
    with pytest.raises(ic.PartialError) as caught:
        personal.delete([photo_id, NOWHERE])
    assert caught.value.succeeded == ()
    assert len(caught.value.failed) == 2
