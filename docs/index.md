# Pileus

An iCloud Photos client for Python and Rust. With your own Apple Account it can:

- sign in with a password, and a code or a security key
- list the personal library and the Shared Library, and fetch what changed since the last time
- download originals, RAWs, Live Photo videos and edited versions
- upload and delete photos, move them to the Shared Library, and attach RAWs
- set favorites, captions and locations
- create and rename albums, add photos to them, and follow their changes

This uploads a photo and sets its caption:

```python
from pileus import ICloud

with ICloud.open("session.json") as icloud:
    library = icloud.photos.personal_library()
    photo_id = library.upload("IMG_0001.JPG").photo_id
    library.set_captions({photo_id: "On the beach"})
```

First, read [Before you use it](before.md), which lists the risks to your account and photos. Then [sign in](sign-in.md) to create
`session.json`.

## Install

```sh
pip install pileus
pip install "pileus[security-key]"   # to sign in with a security key on USB
```

Pileus needs Python 3.12 or later, and does not run on free-threaded Python. The package is compiled for Linux (x86-64 and ARM64,
glibc 2.28 or later), macOS and Windows (x86-64). On other systems, `pip` compiles it, which needs [Rust](https://rustup.rs) 1.93 or
later.

For the Rust library, see [Rust](rust.md).
