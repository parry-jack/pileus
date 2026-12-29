"""The exceptions and warnings of this package."""

from typing import Final

from ._types import PhotoId


class ICloudError(Exception):
    """Base class of all errors from Apple or the connection to it.

    Invalid arguments raise `ValueError`, and problems with local files `OSError`. Errors can be logged: they
    contain no URL, account name or credentials.
    """

    operation: str | None
    """What failed, such as "move photos"."""
    status: int | None
    """The HTTP status of the response, if there was one."""

    def __init__(self, message: str = "", *, operation: str | None = None, status: int | None = None) -> None:
        super().__init__(message)
        self.operation = operation
        self.status = status


class SignInError(ICloudError):
    """Signing in failed."""


class WrongPasswordError(SignInError):
    """The Apple Account or the password is wrong."""


class WrongCodeError(SignInError):
    """The code is wrong. Submit another one to the same challenge."""


class SecurityKeyError(SignInError):
    """The security key did not sign, or Apple rejected the signature."""


class TooManyTriesError(SignInError):
    """Too many wrong passwords or codes in a row. This one was not sent.

    After the second wrong one, each further attempt is delayed, longer every time, so that Apple does not lock the
    account.
    """

    retry_after: float | None
    """Seconds until the next attempt is possible."""

    def __init__(
        self,
        message: str = "",
        *,
        operation: str | None = None,
        status: int | None = None,
        retry_after: float | None = None,
    ) -> None:
        super().__init__(message, operation=operation, status=status)
        self.retry_after = retry_after


class AccountLockedError(SignInError):
    """Apple has locked the account. The person can unlock it at https://iforgot.apple.com."""


class OtherRegionError(SignInError):
    """The account is on the servers of another region, such as mainland China."""

    domain: str | None
    """The domain of that region."""

    def __init__(
        self,
        message: str = "",
        *,
        operation: str | None = None,
        status: int | None = None,
        domain: str | None = None,
    ) -> None:
        super().__init__(message, operation=operation, status=status)
        self.domain = domain


class SignedOutError(ICloudError):
    """Nobody is signed in, or the session has ended. A person has to sign in again.

    All later calls raise this without asking Apple, until `ICloud.sign_in` or `ICloud.refresh`.
    """


class ServiceClosedError(ICloudError):
    """The account has no iCloud Photos, or iCloud on the web is turned off. See `ICloud.web_access`."""


class PermissionDeniedError(ICloudError):
    """Not allowed for this photo or library."""


class NotFoundError(ICloudError):
    """The photo, file, album or library does not exist."""


class AlreadyExistsError(ICloudError):
    """The photo already has another RAW, or the album with this id was deleted."""


class SyncTokenExpiredError(ICloudError):
    """Apple no longer accepts this sync token. Start again without one."""


class StorageFullError(ICloudError):
    """The iCloud storage of the account is full."""


class UnsupportedFileError(ICloudError):
    """Apple does not accept this kind of file."""


class ProcessingFailedError(ICloudError):
    """Apple received the file but could not make a photo of it."""


class TemporaryError(ICloudError):
    """The same call can succeed later. All calls are safe to repeat."""

    retry_after: float | None
    """Seconds to wait before the next call, if Apple gave a time. Asking earlier makes the next wait longer."""

    def __init__(
        self,
        message: str = "",
        *,
        operation: str | None = None,
        status: int | None = None,
        retry_after: float | None = None,
    ) -> None:
        super().__init__(message, operation=operation, status=status)
        self.retry_after = retry_after


class BusyError(TemporaryError):
    """Too many requests, a problem at Apple, or a conflict with another change.

    With `retry_after`, Apple wants no requests for that many seconds. Up to a minute, calls for the same account wait
    automatically. Beyond that, they raise this error at once, with the seconds that remain, and send nothing. This does
    not apply to other processes, so run only one process per account.
    """


class UnreachableError(TemporaryError):
    """No connection to Apple, a broken connection, or no response in time."""


class ProcessingTimeoutError(TemporaryError):
    """Apple has the file but has not finished processing it."""

    photo_id: PhotoId | None
    """The id the photo will have."""

    def __init__(
        self,
        message: str = "",
        *,
        operation: str | None = None,
        status: int | None = None,
        retry_after: float | None = None,
        photo_id: PhotoId | None = None,
    ) -> None:
        super().__init__(message, operation=operation, status=status, retry_after=retry_after)
        self.photo_id = photo_id


class TransferError(TemporaryError):
    """A file arrived incomplete or damaged."""


class RefusedError(ICloudError):
    """Apple refused the request for a reason that this package does not know. The message quotes Apple."""


class UnexpectedAnswerError(ICloudError):
    """Apple's response has an unknown format. Look for a newer version of this package."""


class PartialError(ICloudError):
    """Some of several photos failed. The others are done.

    If all of them failed for the same kind of reason, that error is raised instead.
    """

    succeeded: tuple[PhotoId, ...]
    """The photos that are done, by this call or an earlier one."""
    failed: dict[PhotoId, Exception]
    """The photos that failed, each with its error."""

    def __init__(
        self,
        message: str = "",
        *,
        operation: str | None = None,
        status: int | None = None,
        succeeded: tuple[PhotoId, ...] = (),
        failed: dict[PhotoId, Exception] | None = None,
    ) -> None:
        super().__init__(message, operation=operation, status=status)
        self.succeeded = succeeded
        self.failed = failed or {}

    @property
    def is_temporary(self) -> bool:
        """Whether repeating the call can do the rest: all failures are a `TemporaryError`."""
        return all(isinstance(error, TemporaryError) for error in self.failed.values())


class ClosedError(RuntimeError):
    """The `ICloud` was closed before or during this call."""


class SessionNotSavedWarning(UserWarning):
    """The session has changed but could not be stored. The next call and `ICloud.close` try again."""


class SessionExposedWarning(UserWarning):
    """Others can read or change the session file, and use it to sign in. Fix it with `chmod 600`."""


# By the name of the Rust `ErrorKind`. `Io` is missing: it becomes an `OSError` in the Rust half.
_CLASSES: Final[dict[str, type[Exception]]] = {
    "WrongPassword": WrongPasswordError,
    "WrongCode": WrongCodeError,
    "SecurityKeyRejected": SecurityKeyError,
    "TooManyTries": TooManyTriesError,
    "AccountLocked": AccountLockedError,
    "OtherRegion": OtherRegionError,
    "SignedOut": SignedOutError,
    "ServiceClosed": ServiceClosedError,
    "PermissionDenied": PermissionDeniedError,
    "NotFound": NotFoundError,
    "AlreadyExists": AlreadyExistsError,
    "SyncTokenExpired": SyncTokenExpiredError,
    "StorageFull": StorageFullError,
    "UnsupportedFile": UnsupportedFileError,
    "ProcessingFailed": ProcessingFailedError,
    "Busy": BusyError,
    "Conflict": BusyError,
    "Network": UnreachableError,
    "Timeout": UnreachableError,
    "ProcessingTimeout": ProcessingTimeoutError,
    "Incomplete": TransferError,
    "FingerprintMismatch": ValueError,
    "InvalidInput": ValueError,
    "Refused": RefusedError,
    "UnexpectedAnswer": UnexpectedAnswerError,
}


def make(  # noqa: PLR0917, called from the Rust half
    kind: str,
    message: str,
    operation: str,
    status: int | None,
    retry_after: float | None,
    domain: str | None,
    cause: str | None,
) -> Exception:
    """Create the exception for an error of the Rust half."""
    error = _CLASSES.get(kind, ICloudError)(message)
    if isinstance(error, ICloudError):
        error.operation = operation
        error.status = status
    if isinstance(error, TemporaryError | TooManyTriesError):
        error.retry_after = retry_after
    if isinstance(error, OtherRegionError):
        error.domain = domain
    if cause is not None:
        error.__cause__ = OSError(cause)
    return error


def closed() -> ClosedError:
    """Create the error for a call after `ICloud.close`."""
    return ClosedError("this ICloud is closed")


def nobody_signed_in() -> SignedOutError:
    """Create the error for a call before the first sign-in."""
    return SignedOutError("nobody is signed in: call ICloud.sign_in first")
