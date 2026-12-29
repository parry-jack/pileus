# Design

How Pileus behaves where Apple's API leaves room for choices, for people who change its code. How to use it is described in the
[documentation](docs/index.md).

## Principles

1. **Services are namespaces.** `ICloud` is the account, and everything about photos is under `icloud.photos()`. Another part of iCloud
   would get its own, such as `icloud.notes()`.
2. **An `ICloud` is signed in.** In Rust, signing in returns a challenge or an `ICloud`, never something in between. A failed or abandoned
   sign-in leaves an existing session untouched.
3. **Few types from dependencies are public**: only those of `jiff`, `bytes` and `futures-core`.
4. **Every call is safe to repeat.** What is already done counts as success. The exception is Apple's: it recognizes an uploaded file only
   while its photo is in the personal library, so a program should store the photo's id before moving it (see the example `upload`).
5. **Failures are reported per photo.** A record that can't be read is returned as `Unreadable`, not skipped.
6. **Secrets never appear** in `Debug`, `repr`, errors or logs. See [Secrets](#secrets).
7. **Rust and Python use the same names.** They differ only where the languages' conventions do.

## Errors

| Rust `ErrorKind` | Python | Transient |
| --- | --- | --- |
| `WrongPassword` | `WrongPasswordError` ¹ | |
| `WrongCode` | `WrongCodeError` ¹ | |
| `SecurityKeyRejected` | `SecurityKeyError` ¹ | |
| `TooManyTries` | `TooManyTriesError` ¹ | |
| `AccountLocked` | `AccountLockedError` ¹ | |
| `OtherRegion` | `OtherRegionError` ¹ | |
| `SignedOut` | `SignedOutError` | |
| `ServiceClosed` | `ServiceClosedError` | |
| `PermissionDenied` | `PermissionDeniedError` | |
| `NotFound` | `NotFoundError` | |
| `AlreadyExists` | `AlreadyExistsError`, or `FileExistsError` for a local file | |
| `SyncTokenExpired` | `SyncTokenExpiredError` | |
| `StorageFull` | `StorageFullError` | |
| `UnsupportedFile` | `UnsupportedFileError` | |
| `ProcessingFailed` | `ProcessingFailedError` | |
| `Busy`, `Conflict` | `BusyError` ² | yes |
| `Network` | `UnreachableError` ² | yes |
| `Timeout` | `UnreachableError` ² or `ProcessingTimeoutError` ² | yes |
| `Incomplete` | `TransferError` ² | yes |
| `Io` | the original exception | |
| `FingerprintMismatch`, `InvalidInput` | `ValueError` | |
| `Refused` | `RefusedError` | |
| `UnexpectedAnswer` | `UnexpectedAnswerError` | |

¹ subclass of `SignInError`. ² subclass of `TemporaryError`.

Apple's responses are mapped in this order:

| Response | Kind |
| --- | --- |
| `QUOTA_EXCEEDED` anywhere, 507 | `StorageFull` |
| `AUTHENTICATION_FAILED`, `AUTHENTICATION_REQUIRED`, 401, 421, 450 | `SignedOut`, after one refresh and retry |
| `CONFLICT`, `ATOMIC_ERROR`, a `reason` with "atomic batch" | `Conflict` |
| `THROTTLED`, `TRY_AGAIN_LATER`, `ZONE_BUSY`, `INTERNAL_ERROR`, `SERVICE_UNAVAILABLE`, 408, 429, 500, 502 to 504 | `Busy` |
| `ACCESS_DENIED` | `PermissionDenied` |
| `ZONE_NOT_FOUND`, `NOT_FOUND` | `NotFound` |
| `EXISTS` | `AlreadyExists` |
| 413 or 415 for a new photo | `UnsupportedFile` |
| `client knowledge differs from server knowledge`, also with `TRY_AGAIN_LATER` | `SyncTokenExpired` |
| any other error for `changes` with a token | `SyncTokenExpired` |
| any other error | `Refused` |

- CloudKit reports some errors with the status 200 and a `serverErrorCode` in the body. Moves use `errorCode` or `code`.
- File servers never receive the session, so their 401 is `Refused` and triggers no refresh.
- `domainToUse` in a response of the setup service is `OtherRegion`, whatever the status.
- A requested record that is missing from the response is `UnexpectedAnswer`, so that it can't be mistaken for a deleted photo.
- A page of changes that points back to itself is `UnexpectedAnswer`. Reading it would never end.

## Retries

| Request | Retried after |
| --- | --- |
| Reading libraries, changes, photos and status, getting URLs, starting a download | any transient error |
| Changing records, moving | `Busy` and `Conflict`, which mean that nothing was changed. Not after a lost response |
| Transferring a file's bytes, creating a photo from them | never. The caller repeats the call |
| Refreshing the session | any transient error |
| Signing in | never, except after the `-900007` with which Apple refuses each first attempt |

By default, reading retries for about a minute, plus any rate limits.

## Rate limits

Retrying early extends Apple's rate limit, so Pileus waits for the full duration.

- The duration is the longest of `Retry-After` (seconds or a date), `CKRetryAfter` and `retryAfter` in the body. Apple documents
  `retryAfter` without a unit; Pileus reads it as seconds. More than 24 hours counts as 24.
- It applies to every request of the process for the same account, including transfers, refreshes and sign-ins, across all `ICloud`
  objects. Requests already sent are not aborted.
- It applies whatever the error. File servers are the exception: only their busy errors count, since other errors concern one file.
- Up to `max_delay`, calls wait the full duration plus some jitter. Beyond that, they fail immediately with `Busy` and `retry_after`, and
  no request is sent until the limit ends.
- It is not stored in the session, so other processes don't know about it.

Without a duration from Apple, a busy response delays only the call that received it.

## Session

- On the first "signed out" response, one refresh is shared by all waiting calls, and each request is repeated once. If that fails, all
  later calls fail with `SignedOut` without a request, until `refresh` or a new sign-in succeeds.
- `refresh` first checks the existing session (`validate`). A new session (`accountLogin`) makes Apple send the user an email, so it is
  only created if the old one has ended. A transient error is not taken for a sign-out.
- A session belongs to one account (`dsid`). If a refresh returns another account, it fails with `SignedOut` and the new session is
  discarded. Otherwise photos could go to someone else's account.
- Session JSON has `"version": 1`. Another version, or a missing account, is `InvalidInput`.

## Signing in

- Apple accepts a second factor only once. If a later step fails (`2sv/trust`, `accountLogin`), calling `submit…` again on the same
  challenge continues from that step.
- After two wrong passwords in a row, further attempts for the account are delayed: 5 seconds at first, doubling up to an hour. A locked
  account counts as six wrong passwords. A delay above `max_delay` fails with `TooManyTries`, which is not transient: only a person should
  try again. The codes of one challenge are limited in the same way.
- A 412 during sign-in means that Apple wants to show a notice, such as new terms. Pileus postpones it with `repair/complete` and logs it.
- Password hashing (PBKDF2) is limited to 1,000 to 5,000,000 rounds with a salt of at least 8 bytes. Less would make the password easy to
  recover from the proof, and more would let the server stall the client.
- A security key only signs for `apple.com`, or the host that signs in or one of its parent domains.

## Changes to records

Apple refuses concurrent changes, and creating a photo counts as one. All handles of an `ICloud` share a lock for changes. It is not held
during transfers or between retries. Several processes with one account can still conflict, which ends in `Conflict` at worst.

Records are changed with a change tag looked up while holding the lock. After a conflict, only the photos that failed are retried.

**Favorites and deleting** skip photos that are already in the requested state. A moved photo is `NotFound`. A photo in Recently Deleted
counts as deleted.

**Captions and locations** are set in the same way. An empty caption is stored as an empty value, which is how Photos clears a title. A location
is removed by setting the field to null. The new location has the time of the photo, and 0 as its altitude, speed, direction and accuracies.

**Moving** sends 100 photos per request, always with both records of each photo.

- If Apple refuses a whole request with a permanent error, photos already at the destination count as moved, those in neither library are
  `NotFound`, and the others are sent again. If that explains nothing and the error is unknown, the request is repeated up to twice after a
  delay, because Apple sometimes refuses moves for a moment without a reason. After that, the photos are moved one by one.
- If the response lacks one of a photo's records, the photo's actual location decides.

An error that doesn't concern single photos, such as a lost connection or full storage, ends a batch. It is reported for the affected photos
and all after them. Photos before them keep their results.

**Attaching a RAW** checks for an existing one first. The same RAW counts as success, another one is `AlreadyExists`. If the new file's
fingerprint isn't known in advance, it is compared after the upload and before the record is changed. Any `resOriginalAlt…` field counts as an
existing RAW, even if it can't be read.

**Uploading.** A master is named after its original's fingerprint, so a library has one per file. A file is a duplicate if the personal
library has a photo of it, whatever the file name. If that photo is in Recently Deleted or was moved, Apple creates a new asset. While the
deleted one exists, both share a master, and with it the file name and the RAW.

A photo's date is the one in the file. Apple treats a date without a time zone as UTC, regardless of the upload's `time_zone`. The upload's
time and zone only apply to files without a date.

**Albums** belong to the personal library, even if they contain shared photos. An album is a `CPLAlbum` record, and each photo in it is a
`CPLContainerRelation` named `{asset}-IN-{album}`, so a photo is in an album at most once.

- `create_album` returns an existing album with this id, whatever its name. A deleted album is `AlreadyExists`. The new album comes before all
  others, unless one is already at position 0. Then both are at 0, and their order is undefined. Whether Apple and Photos accept a negative
  position has not been tried. The two root folders don't count for this: their position is always 0.
- `add` and `remove` skip what is already done and send 100 photos per request, each all or nothing. After an error, earlier requests remain
  in effect and repeating the call completes the rest. `add` doesn't check whether the photos exist.
- The album's `userModificationDate` is set in the same request as its photos or its name, since other devices rely on it to notice the change.
- A removed photo's record can remain, marked as deleted. `add` then clears the mark, because the name is taken.

## Reading records

- `filenameEnc` is Base64, or plain text if its type is `STRING`.
- File names are reduced to a safe local name, since other people choose them in a Shared Library: no folders, control characters or
  text-direction characters, nothing that Windows forbids, no leading dot, and at most 200 bytes. An empty result is `None`.
- An asset id that isn't already a safe file name makes the record `Unreadable`, so programs can use ids in file names.
- Albums are only requested of the personal library. Folders (`albumType` 3) are left out, and so are the two root folders, whose ids are
  `----Root-Folder----` and `----Project-Root-Folder----`.
- A sync token from requests without albums also works for requests with them, but Apple does not return the albums from before it.
- When a photo is removed from an album, Apple returns a deleted record without a type, only with the name `{asset}-IN-{album}`. When an album is
  deleted, nothing is returned about its photos. In the Shared Library, a deleted record with such a name is reported as `Removed`.
- `isSparsePrivateRecord` (moved to the Shared Library) and `isExpunged` mean `Removed`.
- The caption is `extendedDescEnc`. `captionEnc` is the title, which is not read. Both are Base64 like `filenameEnc`.
- `locationEnc` is a binary property list: one dictionary with the numbers `lat`, `lon`, `alt`, `course`, `horzAcc`, `speed` and `vertAcc`, and
  the date `timestamp`. Equal values can be one object. Only this format is read. A caption or location that can't be read is `None`, and
  setting another one replaces it.
- An asset without a date has `captured_at: None`. An asset that names no master is `Unreadable`. A photo whose master Apple doesn't return
  has no files and no name.
- `photos` fails as a whole if one photo can't be read, so a missing photo is really not in the library. `photo` returns `None` only if Apple
  says that the photo is gone, deleted or in the other library.
- File fields are `resOriginal…`, `resOriginalAlt…` (RAW) and `resOriginalVidCompl…` (Live Photo) in the master, and `resJPEGFull…` and
  `resVidFull…` (edits) in the asset, each with `FileType`, `FileSize`, `Fingerprint`, `Width`, `Height` and `Res`.

## Transfers

- There is no overall time limit. A transfer fails with `Timeout` when no data moves for `timeout`.
- Uploads are counted and fingerprinted, then compared with Apple's receipt. For a RAW, a receipt without a size or fingerprint is
  `UnexpectedAnswer`. For a new photo, missing values are only logged.
- Downloads are compared with the size and fingerprint in the record. A fingerprint whose first byte isn't 1 is of an unknown type: only the
  size is compared.
- A connection lost before the download starts is `Network`, and during it `Incomplete`.
- Downloaded files get their final name only when complete and written to disk.
- Responses other than files are limited to 16 MiB.
- Dropping a future stops the local work. Apple may still complete what it has received.

## Secrets

- The password never leaves the machine: SRP-6a proves it. Copies and derived values are erased, and the calculation runs in constant time
  (`crypto-bigint`). Traces on the stack and in registers can't be erased.
- A session works like a password. `Debug` and `repr` of `Session`, `ICloud`, challenges and assertions show only the type.
- Errors contain no URL, account or header. Apple's messages are cut to 300 characters, without words that look like an address, a link or
  an id.
- Logs contain the operation, status and duration, but no URL, path or id. `hyper-util` logs hosts and ports itself.
- All URLs, including those in Apple's responses, must use `https` and one of [Apple's iCloud domains](https://support.apple.com/en-us/101555) or
  a configured endpoint. With endpoints on the loopback interface, only loopback URLs are allowed, and proxies are ignored.
- Tokens are only accepted from the account's servers (`auth` and `setup`). Cookies are only sent to their own hosts and never with downloads.
  Redirects are not followed.

## Python package

- **Interrupting**: calls release the GIL and check for signals ten times a second, so Ctrl-C works.
- **Callbacks and sources** run only on the calling thread. Their exceptions are passed on unchanged. `progress` is called about ten times a
  second, even when no data moves, because raising an exception is how to cancel.
- **`changes()`** returns an iterator that isn't exhausted by an error: the next `next()` requests the same page again.
- **File objects** are rewound after a failed call, so that repeating it doesn't upload half a file.
- **After `fork`**, using the parent's objects raises `RuntimeError` instead of hanging.
- **Session file**: if saving fails, the call still returns its result with a `SessionNotSavedWarning`. Later calls try again, and `close()`
  raises the `OSError`. No lock is held during `on_session_change`, which may wait for an event loop.
- **Session file owner**: a file owned by another user is a `PermissionError`, since its session could send photos to their account. A file
  that others can access is a `SessionExposedWarning`, since some file systems report one mode for all files. Symbolic links are only followed
  if they belong to the user or root.
- **A new sign-in** invalidates existing library objects, so that a program can't continue in another account unnoticed.
- **Panics** in Rust raise `RuntimeError`, not `PanicException`, which `except Exception` would miss.
- **Local variables** hold no secrets when an exception leaves the package, since tools such as Sentry report them.

## Tested with a real account

The automated tests use a simulated iCloud, which only covers what is known about Apple's API. These have also worked with a real account:

- signing in with a password and a security key without a PIN, and signing in again, which needed only the password
- renewing a session, listing both libraries, reading all changes, and downloading originals, Live Photo videos, edited photos and RAWs
- uploading, including files that were already uploaded, renamed, deleted or moved
- attaching a RAW, the same one again, and another one
- favorites, deleting, and moving to the Shared Library and back, including photos that share a master
- setting, replacing and removing captions and locations
- creating and renaming an album, adding and removing a photo, adding it again, and deleting the album, and what the changes return for each
- reading changes that include albums with a sync token from before they were requested
- sync tokens that are made up or belong to another library

These are untested with Apple, and based on what other projects report:

- signing in with a code from a device or a text message, or with a security key that has a PIN
- a Shared Library owned by someone else, and Advanced Data Protection
- edited videos, and RAWs of most manufacturers
- a sync token that expired with age
- full storage, and real rate limits
