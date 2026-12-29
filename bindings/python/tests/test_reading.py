"""Libraries, changes and photos."""

import copy
import dataclasses
import pickle
from datetime import UTC, datetime, timedelta

import pytest

import pileus as ic


def test_libraries(fake, icloud, personal, shared):
    assert icloud.photos.libraries() == (personal, shared)
    assert (personal.id, personal.kind, personal.is_owner) == ("PrimarySync", ic.LibraryKind.PERSONAL, True)
    assert (shared.id, shared.kind, shared.is_owner) == ("SharedSync-1", ic.LibraryKind.SHARED, True)
    assert personal != shared
    assert personal != "PrimarySync"
    assert len({personal, icloud.photos.personal_library(), shared}) == 2
    # Equal across `ICloud` objects of the same account.
    with fake.new(session=icloud.session) as other:
        assert other.photos.personal_library() == personal
        assert hash(other.photos.personal_library()) == hash(personal)
    fake.switch(shared_library="joined")
    assert icloud.photos.shared_library().is_owner is False
    fake.switch(shared_library="none")
    assert icloud.photos.shared_library() is None
    assert icloud.photos.libraries() == (personal,)


def test_no_photos_in_this_account(fake, icloud):
    fake.switch(no_libraries=True)
    with pytest.raises(ic.ServiceClosedError):
        icloud.photos.personal_library()


def test_changes(fake, personal):
    ids = [fake.photo(f"{n}.JPG") for n in range(4)]
    pages = personal.changes()
    before = fake.count("changes/zone")
    first = next(pages)
    # Pages are requested lazily.
    assert fake.count("changes/zone") == before + 1
    assert first.has_more
    changes = [*first.changes, *(change for page in pages for change in page.changes)]
    assert [change.id for change in changes if isinstance(change, ic.Asset)] == ids
    assert {change.id for change in changes if isinstance(change, ic.Master)} == {id_.master_id for id_ in ids}
    assert fake.count("changes/zone") > before + 1

    token = list(personal.changes(since=first.next_token))[-1].next_token
    (nothing,) = personal.changes(token)
    assert (nothing.changes, nothing.has_more) == ((), False)
    fake.ask("change", {"library": fake.personal, "name": "0.JPG", "fields": {"isFavorite": {"value": 1}}})
    fake.ask("caption", {"library": fake.personal, "name": "0.JPG", "caption": "On the beach"})
    fake.ask("location", {"library": fake.personal, "name": "0.JPG", "location": [1.5, -2.5]})
    fake.ask("remove", {"library": fake.personal, "name": "1.JPG"})
    unknown = {"recordName": "odd/name", "recordType": "CPLAsset", "fields": {}}
    fake.ask("record", {"library": fake.personal, "record": unknown})
    (page,) = personal.changes(token)
    assert ic.Removed(record_id="1.JPG") in page.changes
    assert ic.Unreadable(record_id="odd/name") in page.changes
    (asset,) = (change for change in page.changes if isinstance(change, ic.Asset))
    assert (asset.id, asset.is_favorite, asset.is_deleted, asset.is_hidden) == (ids[0], True, False, False)
    assert (asset.caption, asset.location) == ("On the beach", ic.Location(latitude=1.5, longitude=-2.5))

    fake.ask("expire-tokens")
    with pytest.raises(ic.SyncTokenExpiredError):
        next(personal.changes(token))


def test_a_page_that_fails_is_asked_for_again(fake, personal):
    """An error must not exhaust the iterator, or the remaining changes would seem to be missing."""
    for n in range(6):
        fake.photo(f"{n}.JPG")
    fake.switch(page_size=2)
    pages = personal.changes()
    seen = list(next(pages).changes)
    for _ in range(2):
        fake.lose("changes/zone")
        fake.fail("changes/zone", 400, {"serverErrorCode": "ACCESS_DENIED"})
        with pytest.raises(ic.PermissionDeniedError):
            next(pages)
    seen += [change for page in pages for change in page.changes]
    assert len(seen) == 12
    assert list(pages) == []


def test_every_field_of_a_photo_and_of_a_change(fake, personal):
    name = "a.HEIC"
    photo_id = fake.photo(name, b"1")
    for file, data in {"raw": b"22", "live_video": b"333", "edited": b"4444", "edited_video": b"55555"}.items():
        fake.photo(name, data, file=file)
    fields = {"isHidden": 1, "isDeleted": 0, "assetDate": 1000, "addedDate": 2000}
    fields = {field: {"value": value} for field, value in fields.items()}
    fake.ask("change", {"library": fake.personal, "name": name, "fields": fields})
    photo = personal.photo(photo_id)
    assert (photo.is_favorite, photo.is_hidden, photo.is_edited) == (False, True, True)
    assert (photo.captured_at.timestamp(), photo.added_at.timestamp()) == (1, 2)
    assert photo.edited_video.size == 5
    personal.delete([photo_id])
    changes = [change for page in personal.changes() for change in page.changes]
    (asset,) = (change for change in changes if isinstance(change, ic.Asset))
    (master,) = (change for change in changes if isinstance(change, ic.Master))
    assert (asset.is_deleted, asset.is_hidden, asset.is_edited, asset.is_favorite) == (True, True, True, False)
    assert (asset.captured_at.timestamp(), asset.added_at.timestamp()) == (1, 2)
    assert (asset.edited.size, asset.edited_video.size) == (4, 5)
    assert (master.filename, master.original.size, master.raw.size, master.live_video.size) == (name, 1, 2, 3)


def test_a_photo(fake, personal):
    photo_id = fake.photo("a.HEIC", b"picture")
    fake.photo("a.HEIC", b"the raw", file="raw")
    fake.photo("a.HEIC", b"a video", file="live_video")
    fake.photo("a.HEIC", b"an edit", file="edited")
    photo = personal.photo(photo_id)
    assert photo.id == photo_id
    assert photo.filename == "a.HEIC"
    assert photo.captured_at == datetime(2026, 5, 28, 20, 26, 40, tzinfo=UTC)
    assert photo.captured_at.tzinfo is UTC
    assert (photo.is_favorite, photo.is_hidden, photo.is_edited) == (False, False, True)
    assert photo.original == ic.FileInfo(
        type_id="public.heic", size=7, fingerprint=ic.fingerprint(b"picture"), dimensions=(6000, 4000)
    )
    files = {file: photo.file(file) for file in ic.PhotoFile}
    assert files[ic.PhotoFile.EDITED_VIDEO] is None
    assert files[ic.PhotoFile.RAW] == photo.raw
    assert [info.size for info in files.values() if info] == [7, 7, 7, 7]
    assert photo.file("raw") == photo.raw
    # Values are immutable, and can be pickled and copied.
    assert pickle.loads(pickle.dumps(photo)) == copy.deepcopy(photo) == photo
    with pytest.raises(dataclasses.FrozenInstanceError):
        photo.filename = "b"
    assert not hasattr(photo, "__dict__")


def test_photos(fake, personal):
    ids = [fake.photo(f"{n}.JPG") for n in range(3)]
    found = personal.photos([ids[2], ic.PhotoId("x", "m-x"), ids[0], ids[2]])
    assert list(found) == [ids[2], ids[0]]
    assert personal.photos(id_ for id_ in ids[:1]).keys() == {ids[0]}
    assert personal.photos([]) == {}
    assert personal.photo(ic.PhotoId("x", "m-x")) is None
    assert sorted(ids, reverse=True) == ids[::-1]
    for wrong in (["0.JPG"], ids[0], [None]):
        with pytest.raises((TypeError, AttributeError)):
            personal.photos(wrong)


@pytest.mark.parametrize(
    ("milliseconds", "expected"),
    [
        (0, datetime(1970, 1, 1, tzinfo=UTC)),
        (-1, datetime(1970, 1, 1, tzinfo=UTC) - timedelta(milliseconds=1)),
        (-3_000_000_000_001, datetime(1874, 12, 7, 18, 39, 59, 999000, tzinfo=UTC)),
        (1_780_000_000_123, datetime(2026, 5, 28, 20, 26, 40, 123000, tzinfo=UTC)),
        (250_000_000_000_000, datetime(9892, 3, 8, 12, 26, 40, tzinfo=UTC)),
        (-100_000_000_000_000, None),  # before the year 1
        (10**17, None),
        (-(2**63), None),
        ("soon", None),
        (None, None),
    ],
)
def test_dates(fake, personal, milliseconds, expected):
    photo_id = fake.photo("a.JPG")
    fields = {"assetDate": {"value": milliseconds, "type": "TIMESTAMP"}, "addedDate": {"value": milliseconds}}
    fake.ask("change", {"library": fake.personal, "name": "a.JPG", "fields": fields})
    photo = personal.photo(photo_id)
    assert photo.captured_at == photo.added_at == expected
    (asset,) = (c for page in personal.changes() for c in page.changes if isinstance(c, ic.Asset))
    assert asset.captured_at == expected
