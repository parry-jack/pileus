"""The data types of the public API."""

from collections.abc import Buffer, Callable, Iterable
from dataclasses import dataclass, field
from datetime import UTC, datetime, timedelta
from enum import StrEnum
from os import PathLike
from typing import Never, Protocol, Self, SupportsIndex, cast

from ._records import AssetRecord, ChangeRecord, FileInfoRecord, MasterRecord, PhotoRecord


class SupportsRead(Protocol):
    """A binary file object to read from."""

    def read(self, size: int, /) -> Buffer:
        """Return up to `size` bytes, or none at the end."""
        ...


class SupportsWrite(Protocol):
    """A binary file object to write to."""

    def write(self, data: bytes, /) -> object:
        """Write `data` and return the number of bytes written. Any other result counts as all of them."""
        ...


type StrPath = str | PathLike[str]
type Source = StrPath | Buffer | SupportsRead
"""A path, bytes or a binary file object. A `str` is always a path."""
type Progress = Callable[[int, int], object]
"""Called with the bytes transferred and the total, on the calling thread. Raise an exception to stop the transfer. If
Apple already has all bytes of an upload by then, it may still create the photo."""


class Run(Protocol):
    """The type of `ICloud._run`."""

    def __call__[**P, T](self, call: Callable[P, T], /, *args: P.args, **kwargs: P.kwargs) -> T:
        """Make a call, and store the session if the call changed it."""
        ...


class LibraryKind(StrEnum):
    """The kind of a library."""

    PERSONAL = "personal"
    """The library of this account."""
    SHARED = "shared"
    """The iCloud Shared Photo Library."""


class PhotoFile(StrEnum):
    """The files a photo can have."""

    ORIGINAL = "original"
    """The picture or video as uploaded."""
    RAW = "raw"
    """The attached RAW."""
    LIVE_VIDEO = "live_video"
    """The video of a Live Photo."""
    EDITED = "edited"
    """The picture with the edits applied."""
    EDITED_VIDEO = "edited_video"
    """The video with the edits applied."""


class WebAccess(StrEnum):
    """Whether iCloud on the web is available for the account."""

    ALLOWED = "allowed"
    """It is on."""
    DISABLED = "disabled"
    """The setting "Access iCloud Data on the Web" is off."""
    APPROVAL_REQUIRED = "approval_required"
    """Advanced Data Protection is on. Access has to be approved on a device, and ends after about an hour."""


class CodeDelivery(StrEnum):
    """The result of `CodeChallenge.request_code`."""

    SENT = "sent"
    """The person's devices show a code."""
    DECLINED = "declined"
    """Apple sends no code now. Some accounts get one as soon as the password is accepted. An iPhone also shows one in
    Settings > [name] > Sign-In & Security > Two-Factor Authentication > Get Verification Code."""


@dataclass(frozen=True, slots=True, order=True)
class PhotoId:
    """The ids of the two records of a photo.

    The asset has what people see and edit, the master has the files. Two photos can share a master.

    Albums, favorites, captions, locations and `delete` only use the id of the asset. If you know only that one,
    `PhotoId(asset_id, "")` is enough for them.
    """

    asset_id: str
    """The id of the asset. Safe to use as a file name if it came from Apple."""
    master_id: str
    """The id of the master. It can contain a `/`."""


@dataclass(frozen=True, slots=True, kw_only=True)
class FileInfo:
    """The details of a file."""

    type_id: str | None
    """The uniform type identifier, such as `public.heic`."""
    size: int
    """In bytes."""
    fingerprint: str | None
    """Equal to `fingerprint` of the file. None if Apple's value has an unknown format."""
    dimensions: tuple[int, int] | None
    """Width and height in pixels. For an attached RAW, the values passed to `attach_raw`."""
    extension: str | None = field(default=None, compare=False, repr=False)
    """The usual extension for this type, such as `dng`. None if the type is unknown.

    Apple stores a name only for the original, in `Photo.filename`."""


@dataclass(frozen=True, slots=True, kw_only=True)
class Location:
    """Where a photo was taken, in degrees."""

    latitude: float
    """From -90 to 90. North is positive."""
    longitude: float
    """From -180 to 180. East is positive."""


@dataclass(frozen=True, slots=True, kw_only=True)
class Photo:
    """A photo, with the data of its asset and its master. All times are in UTC.

    `filename` and `original` are None if the files are not at Apple yet.
    """

    id: PhotoId
    filename: str | None
    """The name the file was uploaded with, made safe to join to a path: no folders, control characters, `.` or `..`."""
    captured_at: datetime | None
    """When the photo was taken."""
    added_at: datetime | None
    """When it came into the library."""
    caption: str | None
    """In a Shared Library, others can change it."""
    location: Location | None
    """Also None if Apple's value cannot be read."""
    is_favorite: bool
    """In a Shared Library, everyone shares the same favorites."""
    is_hidden: bool
    """It is in the Hidden album."""
    is_edited: bool
    original: FileInfo | None
    raw: FileInfo | None
    live_video: FileInfo | None
    edited: FileInfo | None
    edited_video: FileInfo | None

    def file(self, file: PhotoFile) -> FileInfo | None:
        """Return the details of one of its files, or None if it has no such file."""
        files = {
            PhotoFile.ORIGINAL: self.original,
            PhotoFile.RAW: self.raw,
            PhotoFile.LIVE_VIDEO: self.live_video,
            PhotoFile.EDITED: self.edited,
            PhotoFile.EDITED_VIDEO: self.edited_video,
        }
        return files[PhotoFile(file)]


@dataclass(frozen=True, slots=True, kw_only=True)
class Asset:
    """A new or changed asset: what people see and edit of a photo. All times are in UTC."""

    id: PhotoId
    """The ids of this record and of its master."""
    captured_at: datetime | None
    """When the photo was taken."""
    added_at: datetime | None
    """When it came into the library."""
    caption: str | None
    """See `Photo.caption`."""
    location: Location | None
    """See `Photo.location`."""
    is_favorite: bool
    is_hidden: bool
    is_deleted: bool
    """It is in Recently Deleted."""
    is_edited: bool
    edited: FileInfo | None
    edited_video: FileInfo | None


@dataclass(frozen=True, slots=True, kw_only=True)
class Master:
    """A new or changed master: the files of a photo."""

    id: str
    """The `master_id` of the photo."""
    filename: str | None
    """See `Photo.filename`."""
    original: FileInfo | None
    raw: FileInfo | None
    live_video: FileInfo | None


@dataclass(frozen=True, slots=True, kw_only=True)
class AlbumInfo:
    """A new, renamed or deleted album, or one whose photos changed.

    Apple returns the album too when a photo is added or removed. Compare the name to notice a rename. Albums are only
    in the personal library, and folders are left out.
    """

    id: str
    """The id to pass to `Photos.album`."""
    name: str | None
    """None if it could not be read."""
    is_deleted: bool
    """Its photos stay in their libraries."""


@dataclass(frozen=True, slots=True, kw_only=True)
class AddedToAlbum:
    """A photo that is in an album. This is also reported if only its place in the album changed."""

    album_id: str
    asset_id: str
    """The `asset_id` of the photo, which can be in either library."""


@dataclass(frozen=True, slots=True, kw_only=True)
class RemovedFromAlbum:
    """A photo that was removed from an album. If the album was deleted, only the album is reported."""

    album_id: str
    asset_id: str
    """The `asset_id` of the photo, which can be in either library."""


@dataclass(frozen=True, slots=True, kw_only=True)
class Removed:
    """A record that is gone, for example because the photo was moved to the Shared Library."""

    record_id: str
    """The id of an asset, a master or an album."""


@dataclass(frozen=True, slots=True, kw_only=True)
class Unreadable:
    """A record that could not be parsed."""

    record_id: str
    """The id of the record. It can be empty."""


type Change = Asset | Master | AlbumInfo | AddedToAlbum | RemovedFromAlbum | Removed | Unreadable
"""A change to one record.

The asset and the master of a photo come separately, in any order, and one can come without the other. Later versions
may add kinds of change, so ignore those you don't know.
"""


@dataclass(frozen=True, slots=True, kw_only=True)
class ChangePage:
    """One page of changes."""

    changes: tuple[Change, ...]
    """In the order Apple returns them."""
    next_token: str
    """The sync token to continue from. Store it after handling the changes of this page."""
    has_more: bool
    """Whether there are more pages."""


@dataclass(frozen=True, slots=True, kw_only=True)
class UploadResult:
    """The result of an upload."""

    photo_id: PhotoId
    created: bool
    """False if the personal library already had this file, possibly under another name. Apple does not check the Shared
    Library or Recently Deleted."""


@dataclass(frozen=True, slots=True, kw_only=True)
class PhoneNumber:
    """A phone number that can receive a code by text message."""

    id: int
    """Apple's id for this phone number."""
    masked: str
    """The phone number with all but its last digits hidden."""


@dataclass(frozen=True, slots=True, kw_only=True, repr=False)
class SecurityKeyAssertion:
    """The signature of a security key, with the field names of WebAuthn."""

    credential_id: bytes
    authenticator_data: bytes
    signature: bytes
    user_handle: bytes = b""
    """The user handle, if the key returned one."""

    def __repr__(self) -> str:
        return "<SecurityKeyAssertion>"


@dataclass(frozen=True, slots=True, kw_only=True)
class Endpoints:
    """Other servers than Apple's default ones, for tests.

    Each URL must use `https`, or `http` on the loopback interface. Otherwise `ICloud` raises `ValueError`.
    """

    auth: str
    """Replaces `https://idmsa.apple.com/appleauth/auth`."""
    setup: str
    """Replaces `https://setup.icloud.com/setup/ws/1`."""
    home: str
    """Replaces `https://www.icloud.com`."""


class Unpicklable:
    """Base class that refuses pickling and copying."""

    __slots__ = ()

    def __reduce_ex__(self, protocol: SupportsIndex, /) -> Never:
        raise TypeError(f"{type(self).__name__} cannot be pickled or copied")


class Handle[Core](Unpicklable):
    """Base class of objects that are only returned by calls, such as a library."""

    __slots__ = ("__weakref__", "_inner", "_run")
    _inner: Core
    _run: Run

    def __init__(self) -> None:
        raise TypeError(f"{type(self).__name__} objects are returned by calls, and cannot be created directly")

    @classmethod
    def _of(cls, core: Core, run: Run) -> Self:
        handle = cls.__new__(cls)
        handle._inner = core
        handle._run = run
        return handle


def record_name(photo_id: PhotoId) -> tuple[str, str]:
    """Convert an id for the Rust half."""
    # A caller without a type checker could pass the asset id alone, or a whole photo.
    if not isinstance(cast("object", photo_id), PhotoId):
        raise TypeError(f"expected a PhotoId, not {type(photo_id).__name__}")
    return photo_id.asset_id, photo_id.master_id


def record_names(photo_ids: Iterable[PhotoId]) -> list[tuple[str, str]]:
    """Convert several ids for the Rust half."""
    return list(map(record_name, photo_ids))


EPOCH = datetime(1970, 1, 1, tzinfo=UTC)


def _time(milliseconds: int | None) -> datetime | None:
    if milliseconds is None:
        return None
    try:
        # Not fromtimestamp, which rounds, and fails before 1970 on some systems.
        return EPOCH + timedelta(milliseconds=milliseconds)
    except OverflowError:
        # Before the year 1 or after 9999.
        return None


def _info(info: FileInfoRecord | None) -> FileInfo | None:
    return None if info is None else FileInfo(**info)


def _location(degrees: tuple[float, float] | None) -> Location | None:
    return None if degrees is None else Location(latitude=degrees[0], longitude=degrees[1])


def photo_from(photo: PhotoRecord) -> Photo:
    """Convert a photo from the Rust half."""
    return Photo(
        id=PhotoId(photo["asset_id"], photo["master_id"]),
        filename=photo["filename"],
        captured_at=_time(photo["captured_at"]),
        added_at=_time(photo["added_at"]),
        caption=photo["caption"],
        location=_location(photo["location"]),
        is_favorite=photo["is_favorite"],
        is_hidden=photo["is_hidden"],
        is_edited=photo["is_edited"],
        original=_info(photo["original"]),
        raw=_info(photo["raw"]),
        live_video=_info(photo["live_video"]),
        edited=_info(photo["edited"]),
        edited_video=_info(photo["edited_video"]),
    )


def change_from(change: ChangeRecord) -> Change:
    """Convert a change from the Rust half."""
    if change["kind"] == "asset" or change["kind"] == "master":
        return _half_from(change)
    if change["kind"] == "album":
        return AlbumInfo(id=change["id"], name=change["name"], is_deleted=change["is_deleted"])
    if change["kind"] == "added_to_album":
        return AddedToAlbum(album_id=change["album_id"], asset_id=change["asset_id"])
    if change["kind"] == "removed_from_album":
        return RemovedFromAlbum(album_id=change["album_id"], asset_id=change["asset_id"])
    if change["kind"] == "removed":
        return Removed(record_id=change["record_id"])
    return Unreadable(record_id=change["record_id"])


def _half_from(change: AssetRecord | MasterRecord) -> Asset | Master:
    if change["kind"] == "asset":
        return Asset(
            id=PhotoId(change["asset_id"], change["master_id"]),
            captured_at=_time(change["captured_at"]),
            added_at=_time(change["added_at"]),
            caption=change["caption"],
            location=_location(change["location"]),
            is_favorite=change["is_favorite"],
            is_hidden=change["is_hidden"],
            is_deleted=change["is_deleted"],
            is_edited=change["is_edited"],
            edited=_info(change["edited"]),
            edited_video=_info(change["edited_video"]),
        )
    return Master(
        id=change["id"],
        filename=change["filename"],
        original=_info(change["original"]),
        raw=_info(change["raw"]),
        live_video=_info(change["live_video"]),
    )
