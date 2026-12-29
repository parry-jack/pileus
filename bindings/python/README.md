# Pileus

An iCloud Photos client for Python. With your own Apple Account it can:

- sign in with a password, and a code or a security key
- list the personal library and the Shared Library, and fetch what changed since the last time
- download originals, RAWs, Live Photo videos and edited versions
- upload and delete photos, move them to the Shared Library, and attach RAWs
- set favorites, captions and locations
- create and rename albums, add photos to them, and follow their changes

The API is typed, blocking and thread-safe.

**[Documentation](https://parry-jack.github.io/pileus/)** ·
[Changelog](https://parry-jack.github.io/pileus/changelog/) ·
[Source](https://github.com/parry-jack/pileus)

## Before you use it

- Pileus uses the private API behind icloud.com and identifies itself as Safari. Apple can change that API at any time.
- Apple's terms forbid automated use that disrupts the service, and Apple can suspend an account.
- Signing in with a verification code has not been tested with Apple, only with a simulated iCloud. Signing in with a security key
  and most other calls have been [tested with a real account](https://github.com/parry-jack/pileus/blob/main/DESIGN.md#tested-with-a-real-account).
  If you sign in with a code, please
  [report whether it worked](https://github.com/parry-jack/pileus/issues/new?template=tested.yml).
- Keep another copy of photos you cannot lose.

[More about the risks and limits](https://parry-jack.github.io/pileus/before/)

## Install

```sh
pip install pileus
pip install "pileus[security-key]"   # to sign in with a security key on USB
```

Needs Python 3.12 or later.

## Sign in

```python
from getpass import getpass
from pileus import CodeChallenge, ICloud, SecurityKeyChallenge

with ICloud.open("session.json") as icloud:
    challenge = icloud.sign_in(input("Apple Account: "), getpass())
    if isinstance(challenge, CodeChallenge):
        challenge.request_code()
        challenge.submit_code(input("Code: "))
    elif isinstance(challenge, SecurityKeyChallenge):
        raise SystemExit("This account uses a security key: see the documentation.")
```

You sign in again only when the session has ended. **`session.json` works like a password**: anyone who has it is signed in to your account.
[More about signing in](https://parry-jack.github.io/pileus/sign-in/)

## Example

```python
from pileus import Asset, ICloud

with ICloud.open("session.json") as icloud:
    library = icloud.photos.personal_library()

    page = next(library.changes())
    for photo in library.photos(change.id for change in page.changes if isinstance(change, Asset)).values():
        print(photo.captured_at, photo.filename, "with a RAW" if photo.raw else "")

    result = library.upload("IMG_0001.JPG")
    library.attach_raw(result.photo_id, "IMG_0001.DNG", width=6000, height=4000)
```

The documentation has complete programs for [mirroring a library](https://parry-jack.github.io/pileus/mirror/),
[uploading pictures with their RAWs](https://parry-jack.github.io/pileus/upload/) and
[parallel transfers with asyncio](https://parry-jack.github.io/pileus/threads/#asyncio).

## Licence

LGPL-3.0-or-later, without any warranty. Programs under other licences may use it.

Pileus is not affiliated with or endorsed by Apple Inc. iCloud and iCloud Photos are trademarks of Apple Inc.
