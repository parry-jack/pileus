# Python reference

Everything is in the module `pileus`, except `sign`, which is in `pileus.security_key`. All calls block.

## The account

::: pileus.ICloud

::: pileus.Session

::: pileus.CodeChallenge

::: pileus.SecurityKeyChallenge

::: pileus.SecurityKeyAssertion

::: pileus.PhoneNumber

::: pileus.CodeDelivery

::: pileus.WebAccess

::: pileus.Endpoints

## Security keys

Requires `pileus[security-key]`.

::: pileus.security_key.sign

## Photos

::: pileus.Photos

::: pileus.Library

::: pileus.Photo

::: pileus.PhotoId

::: pileus.PhotoFile

::: pileus.Location

::: pileus.FileInfo

::: pileus.LibraryKind

::: pileus.UploadResult

::: pileus.fingerprint

## Changes

::: pileus.ChangePage

::: pileus.Change

::: pileus.Asset

::: pileus.Master

::: pileus.AlbumInfo

::: pileus.AddedToAlbum

::: pileus.RemovedFromAlbum

::: pileus.Removed

::: pileus.Unreadable

## Albums

::: pileus.Album

::: pileus.new_album_id

## Errors

For what to do about each of them, see [Errors](errors.md).

::: pileus.ICloudError
    options:
      show_bases: true

::: pileus.TemporaryError
    options:
      show_bases: true

::: pileus.BusyError
    options:
      show_bases: true

::: pileus.UnreachableError
    options:
      show_bases: true

::: pileus.TransferError
    options:
      show_bases: true

::: pileus.ProcessingTimeoutError
    options:
      show_bases: true

::: pileus.SignedOutError
    options:
      show_bases: true

::: pileus.SignInError
    options:
      show_bases: true

::: pileus.WrongPasswordError
    options:
      show_bases: true

::: pileus.WrongCodeError
    options:
      show_bases: true

::: pileus.TooManyTriesError
    options:
      show_bases: true

::: pileus.SecurityKeyError
    options:
      show_bases: true

::: pileus.AccountLockedError
    options:
      show_bases: true

::: pileus.OtherRegionError
    options:
      show_bases: true

::: pileus.ServiceClosedError
    options:
      show_bases: true

::: pileus.PermissionDeniedError
    options:
      show_bases: true

::: pileus.NotFoundError
    options:
      show_bases: true

::: pileus.AlreadyExistsError
    options:
      show_bases: true

::: pileus.SyncTokenExpiredError
    options:
      show_bases: true

::: pileus.StorageFullError
    options:
      show_bases: true

::: pileus.UnsupportedFileError
    options:
      show_bases: true

::: pileus.ProcessingFailedError
    options:
      show_bases: true

::: pileus.PartialError
    options:
      show_bases: true

::: pileus.RefusedError
    options:
      show_bases: true

::: pileus.UnexpectedAnswerError
    options:
      show_bases: true

::: pileus.ClosedError
    options:
      show_bases: true

::: pileus.SessionNotSavedWarning
    options:
      show_bases: true

::: pileus.SessionExposedWarning
    options:
      show_bases: true

## Argument types

For the parameters `source`, `to` and `progress`.

::: pileus.Source

::: pileus.StrPath

::: pileus.SupportsRead

::: pileus.SupportsWrite

::: pileus.Progress
