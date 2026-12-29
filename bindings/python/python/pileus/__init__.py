"""An iCloud Photos client.

    with ICloud.open("session.json") as icloud:
        for page in icloud.photos.personal_library().changes():
            print(len(page.changes))

All calls block, and are safe to repeat. After a `TemporaryError`, repeating the call later can succeed.

Apple does not document this API and can change it at any time. Its terms forbid automated use that disrupts the
service, and Apple can suspend an account. This package is not affiliated with or endorsed by Apple Inc.
"""

from ._account import CodeChallenge, ICloud, SecurityKeyChallenge, Session
from ._albums import Album, new_album_id
from ._errors import (
    AccountLockedError,
    AlreadyExistsError,
    BusyError,
    ClosedError,
    ICloudError,
    NotFoundError,
    OtherRegionError,
    PartialError,
    PermissionDeniedError,
    ProcessingFailedError,
    ProcessingTimeoutError,
    RefusedError,
    SecurityKeyError,
    ServiceClosedError,
    SessionExposedWarning,
    SessionNotSavedWarning,
    SignedOutError,
    SignInError,
    StorageFullError,
    SyncTokenExpiredError,
    TemporaryError,
    TooManyTriesError,
    TransferError,
    UnexpectedAnswerError,
    UnreachableError,
    UnsupportedFileError,
    WrongCodeError,
    WrongPasswordError,
)
from ._files import fingerprint
from ._photos import Library, Photos
from ._types import (
    AddedToAlbum,
    AlbumInfo,
    Asset,
    Change,
    ChangePage,
    CodeDelivery,
    Endpoints,
    FileInfo,
    LibraryKind,
    Location,
    Master,
    PhoneNumber,
    Photo,
    PhotoFile,
    PhotoId,
    Progress,
    Removed,
    RemovedFromAlbum,
    SecurityKeyAssertion,
    Source,
    StrPath,
    SupportsRead,
    SupportsWrite,
    Unreadable,
    UploadResult,
    WebAccess,
)

__all__ = [
    "AccountLockedError",
    "AddedToAlbum",
    "Album",
    "AlbumInfo",
    "AlreadyExistsError",
    "Asset",
    "BusyError",
    "Change",
    "ChangePage",
    "ClosedError",
    "CodeChallenge",
    "CodeDelivery",
    "Endpoints",
    "FileInfo",
    "ICloud",
    "ICloudError",
    "Library",
    "LibraryKind",
    "Location",
    "Master",
    "NotFoundError",
    "OtherRegionError",
    "PartialError",
    "PermissionDeniedError",
    "PhoneNumber",
    "Photo",
    "PhotoFile",
    "PhotoId",
    "Photos",
    "ProcessingFailedError",
    "ProcessingTimeoutError",
    "Progress",
    "RefusedError",
    "Removed",
    "RemovedFromAlbum",
    "SecurityKeyAssertion",
    "SecurityKeyChallenge",
    "SecurityKeyError",
    "ServiceClosedError",
    "Session",
    "SessionExposedWarning",
    "SessionNotSavedWarning",
    "SignInError",
    "SignedOutError",
    "Source",
    "StorageFullError",
    "StrPath",
    "SupportsRead",
    "SupportsWrite",
    "SyncTokenExpiredError",
    "TemporaryError",
    "TooManyTriesError",
    "TransferError",
    "UnexpectedAnswerError",
    "UnreachableError",
    "Unreadable",
    "UnsupportedFileError",
    "UploadResult",
    "WebAccess",
    "WrongCodeError",
    "WrongPasswordError",
    "fingerprint",
    "new_album_id",
]


def _name_what_people_import() -> None:
    """Have tracebacks and `help` say `pileus.PhotoId`, and not which file it happens to be in."""
    for name in __all__:
        exported = globals()[name]
        if isinstance(exported, type):
            exported.__module__ = __name__


_name_what_people_import()
