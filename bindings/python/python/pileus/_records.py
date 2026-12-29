"""The dictionaries that the Rust half returns. Times are milliseconds since 1970."""

from typing import Literal, TypedDict


class FileInfoRecord(TypedDict):
    """Converted to a `FileInfo`."""

    type_id: str | None
    extension: str | None
    size: int
    fingerprint: str | None
    dimensions: tuple[int, int] | None


class PhotoRecord(TypedDict):
    """Converted to a `Photo`."""

    asset_id: str
    master_id: str
    filename: str | None
    captured_at: int | None
    added_at: int | None
    caption: str | None
    location: tuple[float, float] | None
    is_favorite: bool
    is_hidden: bool
    is_edited: bool
    original: FileInfoRecord | None
    raw: FileInfoRecord | None
    live_video: FileInfoRecord | None
    edited: FileInfoRecord | None
    edited_video: FileInfoRecord | None


class AssetRecord(TypedDict):
    """Converted to an `Asset`."""

    kind: Literal["asset"]
    asset_id: str
    master_id: str
    captured_at: int | None
    added_at: int | None
    caption: str | None
    location: tuple[float, float] | None
    is_favorite: bool
    is_hidden: bool
    is_deleted: bool
    is_edited: bool
    edited: FileInfoRecord | None
    edited_video: FileInfoRecord | None


class MasterRecord(TypedDict):
    """Converted to a `Master`."""

    kind: Literal["master"]
    id: str
    filename: str | None
    original: FileInfoRecord | None
    raw: FileInfoRecord | None
    live_video: FileInfoRecord | None


class AlbumRecord(TypedDict):
    """Converted to an `AlbumInfo`."""

    kind: Literal["album"]
    id: str
    name: str | None
    is_deleted: bool


class AddedToAlbumRecord(TypedDict):
    """Converted to an `AddedToAlbum`."""

    kind: Literal["added_to_album"]
    album_id: str
    asset_id: str


class RemovedFromAlbumRecord(TypedDict):
    """Converted to a `RemovedFromAlbum`."""

    kind: Literal["removed_from_album"]
    album_id: str
    asset_id: str


class RemovedRecord(TypedDict):
    """Converted to a `Removed`."""

    kind: Literal["removed"]
    record_id: str


class UnreadableRecord(TypedDict):
    """Converted to an `Unreadable`."""

    kind: Literal["unreadable"]
    record_id: str


type ChangeRecord = (
    AssetRecord
    | MasterRecord
    | AlbumRecord
    | AddedToAlbumRecord
    | RemovedFromAlbumRecord
    | RemovedRecord
    | UnreadableRecord
)
