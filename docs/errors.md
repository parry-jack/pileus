# Errors

Errors from Apple are subclasses of `ICloudError`, with the `operation` that failed and the HTTP `status`, if there was one. Invalid
arguments raise `ValueError`, and problems with local files `OSError`.

| Error | What to do |
| --- | --- |
| `TemporaryError`: `BusyError`, `UnreachableError`, `TransferError`, `ProcessingTimeoutError` | Repeat the call later. `retry_after` has the seconds, if Apple gave a time |
| `SignedOutError` | Sign in again |
| `SignInError`: `WrongPasswordError`, `WrongCodeError`, `TooManyTriesError`, `SecurityKeyError`, `AccountLockedError`, `OtherRegionError` | Tell the user. Don't retry automatically |
| `ServiceClosedError` | Call `icloud.web_access()` to see whether iCloud on the web is turned off |
| `SyncTokenExpiredError` | Call `changes` without a token |
| `NotFoundError`, `PermissionDeniedError`, `AlreadyExistsError`, `UnsupportedFileError`, `ProcessingFailedError` | Skip this photo or file |
| `PartialError` | `failed` has the photos that failed, each with its error. The others are done |
| `StorageFullError` | Free up space in iCloud |
| `RefusedError`, `UnexpectedAnswerError` | Look for a newer version of Pileus |

After a `SignedOutError`, all calls raise it without asking Apple, until you call `sign_in` or `refresh`. After `close`, all calls
raise `ClosedError`, which is a `RuntimeError`.

Later versions may add subclasses. Catch `TemporaryError` and `ICloudError` for errors you don't handle by name.

## Repeating calls

All calls are safe to repeat: work that is already done counts as success. The one exception is uploading a file whose photo was
[moved or deleted](upload.md#uploading-a-file-again), which creates a second photo.

Calls that only read retry automatically for about a minute. Uploads and downloads do not:

```python
import time
from pileus import ICloud, TemporaryError


def upload(library, path, tries=5):
    for attempt in range(1, tries + 1):
        try:
            return library.upload(path)
        except TemporaryError as error:
            if attempt == tries:
                raise
            time.sleep(error.retry_after or 2**attempt)


with ICloud.open("session.json") as icloud:
    print(upload(icloud.photos.personal_library(), "IMG_0003.JPG").photo_id)
```

## Rate limits

When Apple answers with `Retry-After`, Pileus sends nothing for that account until the time is over. Asking earlier makes the
next wait longer.

- **Up to a minute**: calls wait automatically. Only a call in the middle of an upload raises `BusyError`; repeat it.
- **Longer**: calls raise `BusyError` at once, with the remaining seconds in `retry_after`.

This applies to all `ICloud` objects of the account in the same process, and to `sign_in`. It does not apply to other processes, so run
only one process per account.
