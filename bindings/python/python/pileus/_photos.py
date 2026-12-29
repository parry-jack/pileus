"""The two photo libraries of an account."""

import io
import os
from collections.abc import Callable, Iterable, Iterator, Mapping
from datetime import datetime, timedelta
from typing import Self, cast
from zoneinfo import ZoneInfo

from . import _core
from ._albums import Album
from ._errors import PartialError, ProcessingTimeoutError
from ._files import open_source, target_path, writer
from ._types import (
    EPOCH,
    ChangePage,
    FileInfo,
    Handle,
    LibraryKind,
    Location,
    Photo,
    PhotoFile,
    PhotoId,
    Progress,
    Source,
    StrPath,
    SupportsWrite,
    UploadResult,
    change_from,
    photo_from,
    record_name,
    record_names,
)

type _Outcome = list[tuple[str, str, Exception | None]]


class _Pages:
    """The iterator of `Library.changes`. Not a generator, since that would end after an error."""

    __slots__ = ("_has_more", "_library", "_since")

    def __init__(self, library: "Library", since: str | None) -> None:
        self._library = library
        self._since = since
        self._has_more = True

    def __iter__(self) -> Self:
        return self

    def __next__(self) -> ChangePage:
        if not self._has_more:
            raise StopIteration
        library = self._library
        changes, next_token, has_more = library._run(library._inner.changes, self._since)
        page = ChangePage(changes=tuple(map(change_from, changes)), next_token=next_token, has_more=has_more)
        self._since, self._has_more = next_token, has_more
        return page


class Photos(Handle[_core.ICloud]):
    """iCloud Photos of one account, from `ICloud.photos`."""

    __slots__ = ()

    def libraries(self) -> tuple["Library", ...]:
        """List the libraries: the personal one, then the Shared Library if there is one.

        Raises `ServiceClosedError` if the account has no iCloud Photos, or if iCloud on the web is turned off.
        """
        return tuple(Library._of(library, self._run) for library in self._run(self._inner.libraries))

    def personal_library(self) -> "Library":
        """Return the personal library."""
        return Library._of(self._run(self._inner.personal_library), self._run)

    def shared_library(self) -> "Library | None":
        """Return the Shared Library, or None if this account has not created or joined one."""
        return next((library for library in self.libraries() if library.kind is LibraryKind.SHARED), None)

    def create_album(self, name: str, *, album_id: str) -> Album:
        """Create an album, which shows its photos by date.

        Get an `album_id` from `new_album_id`. If an album with this id exists, it is returned unchanged. Raises
        `AlreadyExistsError` if it was deleted.

        The new album is listed first, unless another one is already at position 0, the lowest that Pileus uses. The
        order of albums at the same position is undefined.
        """
        return Album._of(self._run(self._inner.create_album, name, album_id), self._run)

    def album(self, album_id: str) -> Album | None:
        """Look up an album. Returns None if there is none with this id, or if it was deleted."""
        album = self._run(self._inner.album, album_id)
        return None if album is None else Album._of(album, self._run)

    def __repr__(self) -> str:
        return "<Photos>"


class Library(Handle[_core.Library]):
    """A photo library, from `ICloud.photos`. Two objects are equal if they are the same library of the same account.

    All calls are safe to repeat. Those that only read retry automatically for about a minute after a `TemporaryError`;
    uploads and downloads do not.
    """

    __slots__ = ()

    @property
    def id(self) -> str:
        """The id of the library, which never changes. Store sync tokens under it."""
        return self._inner.id

    @property
    def kind(self) -> LibraryKind:
        """Whether this is the personal library or the Shared Library."""
        return LibraryKind(self._inner.kind)

    @property
    def is_owner(self) -> bool:
        """Whether this account created the library. False for a Shared Library it has joined."""
        return self._inner.is_owner

    def changes(self, since: str | None = None) -> Iterator[ChangePage]:
        """Iterate over the changes since a sync token, or without one over everything in the library.

        Each page has about two hundred records and is fetched when you ask for it. After handling a page, store its
        `next_token` to continue from there later. After an error, the next `next` fetches the same page again.

        Raises `SyncTokenExpiredError` if Apple no longer accepts the token. Start again without one.
        """
        return _Pages(self, since)

    def photo(self, photo_id: PhotoId) -> Photo | None:
        """Look up a photo. Returns None if it is not in this library, or is in Recently Deleted.

        Raises `NotFoundError` if the library itself is gone.
        """
        return self.photos([photo_id]).get(photo_id)

    def photos(self, photo_ids: Iterable[PhotoId]) -> dict[PhotoId, Photo]:
        """Look up photos. Those that are not in this library, or are in Recently Deleted, are left out.

        A photo whose files are not at Apple yet has no `original`.
        """
        photos = map(photo_from, self._run(self._inner.photos, record_names(photo_ids)))
        return {photo.id: photo for photo in photos}

    def upload(
        self,
        source: Source,
        *,
        filename: str | None = None,
        size: int | None = None,
        modified_at: datetime | None = None,
        time_zone: ZoneInfo | None = None,
        wait: float = 300.0,
        progress: Progress | None = None,
    ) -> UploadResult:
        """Upload a file to the personal library, and wait until Apple has made a photo of it.

        Uploading a file twice does not create a second photo, even under another name: `created` of the result is
        false. Apple only checks the personal library for this. Once the photo has been moved or deleted, the same
        file creates a second photo. Store the `photo_id` before you move a photo, and check it with `photo` before you
        upload the file again. If the first photo is in Recently Deleted, the new one gets its name and its RAW.

        `source` is a path, bytes or a file object, which is read from its current position to its end. Without a path,
        a `filename` is required. A source without a known length, such as a pipe, needs its `size`; if the actual
        length differs, this raises `ValueError` and no photo is created. After an error, a file object is back at its
        start position.

        `modified_at` is used if the picture has no date. The default is the modification time of the file, or now. It
        needs a time zone. `time_zone` overrides that zone, and defaults to the one of this machine. Apple reads a date
        in the picture that has no time zone as UTC.

        If Apple needs longer than `wait` seconds to process the file, this raises `ProcessingTimeoutError`, which has
        the `photo_id`. With 0 it does not wait. `UnsupportedFileError`, `ProcessingFailedError` and `StorageFullError`
        mean that no photo was created. After a `TemporaryError`, repeat the call.
        """
        _check_wait(wait)
        with open_source(source, size) as opened:
            name = opened.filename if filename is None else filename
            if name is None:
                raise ValueError("pass a filename: the source is not a path")
            moment, zone = _moment(opened.modified_at if modified_at is None else modified_at, time_zone)
            length = _length_of(opened.reader.size)
            result = self._run(self._inner.upload, opened.reader, length, name, moment, zone, progress)
            (asset_id, master_id), job = result
            photo_id = PhotoId(asset_id, master_id)
            # Inside the block, so that a file object is rewound if this fails: the caller has to send it again.
            if job is not None and wait > 0:
                try:
                    self._run(job.wait, wait)
                except ProcessingTimeoutError as error:
                    error.photo_id = photo_id
                    raise
        return UploadResult(photo_id=photo_id, created=job is not None)

    def attach_raw(
        self,
        photo_id: PhotoId,
        source: Source,
        *,
        width: int,
        height: int,
        type_id: str | None = None,
        filename: str | None = None,
        size: int | None = None,
        progress: Progress | None = None,
    ) -> None:
        """Attach a RAW to a photo. It moves and gets deleted together with the photo.

        `source` and `size` work as in `upload`. `width` and `height` are the pixels of the sensor: the longer side is
        the width, even for a portrait photo. The type of the RAW is derived from the extension of the path or
        `filename`, or set with `type_id`, such as `com.adobe.raw-image`.

        If the photo has the same RAW already, nothing is sent, unless the source can only be read once, such as a pipe.
        Raises `AlreadyExistsError` if the photo has another RAW, which is kept.
        """
        names = record_name(photo_id)
        for side in (width, height):
            if not 0 < side < 2**32:
                raise ValueError("width and height must be positive numbers of pixels")
        with open_source(source, size) as opened:
            name = opened.filename if filename is None else filename
            if type_id is None:
                extension = os.path.splitext(name or "")[1].removeprefix(".")
                type_id = _core.raw_type_id(extension)
            if type_id is None:
                raise ValueError("unknown RAW type: pass a filename with its extension, or a type_id")
            length = _length_of(opened.reader.size)
            # With the fingerprint, a RAW that is already attached is not sent again.
            known = None
            if opened.reader.can_start_over:
                known = opened.reader.fingerprint()
                opened.reader.start_over()
            self._run(self._inner.attach_raw, names, opened.reader, length, type_id, width, height, known, progress)

    def copy_raw(self, source: PhotoId, *, to: PhotoId) -> None:
        """Attach a copy of a RAW that is a separate photo in this library to another photo.

        The separate photo stays. The RAW is downloaded and uploaded again. Raises the errors of `attach_raw`, and
        `ValueError` if `source` is not a RAW.
        """
        self._run(self._inner.copy_raw, record_name(source), record_name(to))

    def download(
        self,
        photo_id: PhotoId,
        to: StrPath | SupportsWrite,
        *,
        file: PhotoFile = PhotoFile.ORIGINAL,
        overwrite: bool = False,
        progress: Progress | None = None,
    ) -> FileInfo:
        """Download a file of a photo, and verify its size and fingerprint.

        If `to` is a path, the file is written under a temporary name in the same folder and renamed when it is
        complete. An error leaves nothing behind. The folder must exist. Raises `FileExistsError` if the path exists,
        unless `overwrite` is true.

        If `to` is a file object, don't use what was written until this has returned: the content is verified at the
        end.

        Raises `NotFoundError` if the photo is not in this library or has no such file. Photos in Recently Deleted can
        be downloaded.
        """
        names, kind = record_name(photo_id), PhotoFile(file).value
        if isinstance(to, str | os.PathLike):
            path = target_path(to, overwrite=overwrite)
            info = self._run(self._inner.save, names, kind, path, overwrite, progress)
        else:
            info = self._run(self._inner.stream, names, kind, writer(to), progress)
        return FileInfo(**info)

    def read(self, photo_id: PhotoId, *, file: PhotoFile = PhotoFile.ORIGINAL) -> bytes:
        """Download a file of a photo into memory. Verified as in `download`."""
        buffer = io.BytesIO()
        self.download(photo_id, buffer, file=file)
        return buffer.getvalue()

    def move(self, photo_ids: Iterable[PhotoId], *, to: "Library") -> None:
        """Move photos to the other library of this account, with all their files. They keep their ids.

        Photos that are already there count as moved. Raises `NotFoundError` for photos in neither library, and
        `PartialError` if only some of the photos failed.
        """
        self._change("move photos", self._inner.move_to, record_names(photo_ids), to._inner)

    def set_favorite(self, photo_ids: Iterable[PhotoId], *, favorite: bool = True) -> None:
        """Mark photos as favorites, or unmark them with `favorite=False`. In a Shared Library everyone sees this.

        Raises `PartialError` if only some of the photos failed.
        """
        self._change("set favorites", self._inner.set_favorite, record_names(photo_ids), favorite)

    def set_captions(self, captions: Mapping[PhotoId, str]) -> None:
        """Set the captions of photos. An empty one removes the caption. In a Shared Library everyone sees this.

        Raises `PartialError` if only some of the photos failed.
        """
        self._change("set captions", self._inner.set_captions, [(record_name(i), c) for i, c in captions.items()])

    def set_locations(self, locations: Mapping[PhotoId, Location | None]) -> None:
        """Set where photos were taken, or remove their location with None. In a Shared Library everyone sees this.

        The altitude, speed and direction that a camera recorded are lost.

        Raises `ValueError` if a latitude or longitude is out of range, and `PartialError` if only some of the photos
        failed.
        """
        degrees = [
            (record_name(photo_id), None if location is None else (location.latitude, location.longitude))
            for photo_id, location in locations.items()
        ]
        self._change("set locations", self._inner.set_locations, degrees)

    def delete(self, photo_ids: Iterable[PhotoId]) -> None:
        """Move photos to Recently Deleted.

        For 30 days they can be restored in Photos or on icloud.com, but not with Pileus.

        Raises `PartialError` if only some of the photos failed.
        """
        self._change("delete photos", self._inner.delete, record_names(photo_ids))

    def _change[**P](self, operation: str, call: Callable[P, _Outcome], *args: P.args, **kwargs: P.kwargs) -> None:
        outcome = self._run(call, *args, **kwargs)
        succeeded = tuple(PhotoId(asset_id, master_id) for asset_id, master_id, error in outcome if error is None)
        failed = {PhotoId(asset_id, master_id): error for asset_id, master_id, error in outcome if error is not None}
        if not failed:
            return
        first = next(iter(failed.values()))
        if not succeeded and len({type(error) for error in failed.values()}) == 1:
            raise first
        count = len(failed) + len(set(succeeded))
        words = f"cannot {operation}: {len(failed)} of {count} photos failed. The first: {first}"
        raise PartialError(words, operation=operation, succeeded=succeeded, failed=failed) from first

    def __eq__(self, other: object) -> bool:
        return self._inner == other._inner if isinstance(other, Library) else NotImplemented

    def __hash__(self) -> int:
        return hash(self._inner)

    def __repr__(self) -> str:
        # Not the id, which identifies the account.
        return f"<Library kind={self.kind.value!r}>"


def _check_wait(wait: float) -> None:
    # Written this way to reject NaN too.
    if not wait >= 0:
        raise ValueError("wait must not be negative")


def _length_of(size: int | None) -> int:
    if size is None:
        raise ValueError("the length of this source is unknown: pass its size")
    return size


def _moment(at: datetime | None, zone: ZoneInfo | None) -> tuple[tuple[int, int] | None, str | None]:
    """Convert a time to microseconds since 1970, its UTC offset in seconds, and the name of its time zone."""
    if at is not None and at.utcoffset() is None:
        raise ValueError("modified_at must have a time zone")
    # A caller without a type checker could pass another tzinfo, such as datetime.UTC.
    if zone is not None and not isinstance(cast("object", zone), ZoneInfo):
        raise TypeError("time_zone must be a zoneinfo.ZoneInfo")
    if zone is not None:
        try:
            at = datetime.now(zone) if at is None else at.astimezone(zone)
        except OverflowError:
            raise ValueError("modified_at is out of range") from None
    elif at is not None and isinstance(at.tzinfo, ZoneInfo):
        zone = at.tzinfo
    if at is None:
        return None, None
    if zone is not None and zone.key is None:  # pyright: ignore[reportUnnecessaryComparison]
        raise ValueError("time_zone has no name: make it with ZoneInfo(name)")
    offset = at.utcoffset() or timedelta()
    moment = (at - EPOCH) // timedelta(microseconds=1), round(offset.total_seconds())
    return moment, None if zone is None else zone.key
