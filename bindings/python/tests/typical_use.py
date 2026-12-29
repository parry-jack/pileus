"""Typical code for the type checkers, which verify each `assert_type`. It is never run."""

import io
from collections.abc import Iterator, Sequence
from datetime import datetime
from pathlib import Path
from typing import assert_never, assert_type
from zoneinfo import ZoneInfo

from pileus import (
    AddedToAlbum,
    Album,
    AlbumInfo,
    Asset,
    Change,
    ChangePage,
    CodeChallenge,
    CodeDelivery,
    Endpoints,
    FileInfo,
    ICloud,
    ICloudError,
    Library,
    LibraryKind,
    Location,
    Master,
    PartialError,
    PhoneNumber,
    Photo,
    PhotoFile,
    PhotoId,
    Removed,
    RemovedFromAlbum,
    SecurityKeyAssertion,
    SecurityKeyChallenge,
    Session,
    TemporaryError,
    Unreadable,
    UploadResult,
    WebAccess,
    fingerprint,
    new_album_id,
)
from pileus.security_key import sign


class MyICloud(ICloud):
    pass


def sign_in(path: Path) -> ICloud:
    assert_type(MyICloud.open(path), MyICloud)
    with ICloud.open(
        path, timeout=20, endpoints=Endpoints(auth="https://a", setup="https://b", home="https://c")
    ) as icloud:
        assert_type(icloud.session, Session | None)
        assert_type(icloud.apple_account, str | None)
        challenge = icloud.sign_in("someone@example.com", "password")
        if isinstance(challenge, CodeChallenge):
            assert_type(challenge.request_code(), CodeDelivery)
            assert_type(challenge.phone_numbers, tuple[PhoneNumber, ...])
            challenge.request_sms(challenge.phone_numbers[0])
            challenge.submit_sms_code(challenge.phone_numbers[0], "123456")
        elif isinstance(challenge, SecurityKeyChallenge):
            assertion = sign(challenge, ask_pin=lambda: "1234", on_touch=lambda: print("touch"))
            assert_type(assertion, SecurityKeyAssertion)
            challenge.submit(assertion)
        else:
            assert_type(challenge, None)
        assert_type(icloud.web_access(), WebAccess)
        icloud.refresh()
    saved: list[str] = []
    return ICloud(Session.from_json("{}"), on_session_change=lambda session: saved.append(session.to_json()))


def describe(change: Change) -> str:
    match change:
        case Asset(id=photo_id, captured_at=captured_at):
            assert_type(captured_at, datetime | None)
            return photo_id.asset_id
        case Master():
            return change.filename or ""
        case AlbumInfo(id=album_id, name=name):
            return name or album_id
        case AddedToAlbum() | RemovedFromAlbum():
            return change.album_id
        case Removed() | Unreadable():
            return change.record_id
        case _:
            assert_never(change)


def follow(library: Library, token: str | None) -> str | None:
    assert_type(library.changes(token), Iterator[ChangePage])
    for page in library.changes(since=token):
        print([describe(change) for change in page.changes])
        token = page.next_token
    return token


def transfer(icloud: ICloud, data: bytearray, raw: io.BufferedReader) -> None:
    personal, shared = icloud.photos.personal_library(), icloud.photos.shared_library()
    assert_type(personal, Library)
    assert_type(shared, Library | None)
    result = personal.upload("a.jpg", modified_at=datetime.now(ZoneInfo("Europe/Berlin")), wait=0)
    assert_type(result, UploadResult)
    personal.upload(
        Path("a.jpg"), time_zone=ZoneInfo("Europe/Berlin"), progress=lambda done, total: print(done / total)
    )
    personal.upload(data, filename="b.jpg")
    personal.upload(memoryview(data), filename="b.jpg")
    personal.attach_raw(result.photo_id, raw, width=1, height=1, filename="a.dng", size=5)
    personal.copy_raw(result.photo_id, to=PhotoId("a", "b"))
    assert_type(personal.photo(result.photo_id), Photo | None)
    assert_type(personal.photos({result.photo_id}), dict[PhotoId, Photo])
    assert_type(personal.download(result.photo_id, Path("c"), file=PhotoFile.RAW, overwrite=True), FileInfo)
    personal.download(result.photo_id, io.BytesIO())
    with Path("d").open("wb") as file:
        personal.download(result.photo_id, file)
    assert_type(personal.read(result.photo_id), bytes)
    assert_type(fingerprint(b"a"), str)
    assert_type(new_album_id(), str)
    album = icloud.photos.create_album("Holiday", album_id=new_album_id())
    assert_type(album, Album)
    assert_type(icloud.photos.album(album.id), Album | None)
    assert_type(album.name, str | None)
    album.add([result.photo_id])
    album.remove(photo_id for photo_id in [result.photo_id])
    assert_type(album.contained([result.photo_id]), set[PhotoId])
    album.rename("Beach")
    album.delete()
    if shared is not None and shared.kind is LibraryKind.SHARED:
        personal.move([result.photo_id], to=shared)


def change(library: Library, ids: Sequence[PhotoId]) -> float | None:
    try:
        library.set_favorite(ids)
        library.set_favorite(ids, favorite=False)
        library.set_captions(dict.fromkeys(ids, "On the beach"))
        library.set_locations({ids[0]: Location(latitude=-33.8915, longitude=151.2767), ids[1]: None})
        library.delete(photo_id for photo_id in ids)
    except PartialError as error:
        assert_type(error.failed, dict[PhotoId, Exception])
        assert_type(error.succeeded, tuple[PhotoId, ...])
    except TemporaryError as error:
        return error.retry_after
    except ICloudError as error:
        assert_type(error.status, int | None)
        assert_type(error.operation, str | None)
    return None
