# Pileus

[![CI](https://github.com/parry-jack/pileus/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/parry-jack/pileus/actions/workflows/ci.yml?query=branch%3Amain)
[![Tests](https://parry-jack.github.io/pileus/badges/tests.svg)](https://parry-jack.github.io/pileus/tests/)
[![Coverage](https://parry-jack.github.io/pileus/badges/coverage.svg)](https://parry-jack.github.io/pileus/tests/)
[![Licence: LGPL-3.0-or-later](https://parry-jack.github.io/pileus/badges/licence.svg)](COPYING.LESSER)

An iCloud Photos client for Rust and Python. With your own Apple Account it can:

- sign in with a password, and a code or a security key
- list the personal library and the Shared Library, and fetch what changed since the last time
- download originals, RAWs, Live Photo videos and edited versions
- upload and delete photos, move them to the Shared Library, and attach RAWs
- set favorites, captions and locations
- create and rename albums, add photos to them, and follow their changes

**[Documentation](https://parry-jack.github.io/pileus/)** ·
[Rust reference](https://docs.rs/pileus) ·
[PyPI](https://pypi.org/project/pileus/) ·
[crates.io](https://crates.io/crates/pileus)

## Before you use it

- Pileus uses the private API behind icloud.com and identifies itself as Safari. Apple can change that API at any time.
- Apple's terms forbid automated use that disrupts the service, and Apple can suspend an account.
- Signing in with a verification code has not been tested with Apple, only with [a simulated iCloud](crates/fake-icloud). Signing
  in with a security key and most other calls have been [tested with a real account](DESIGN.md#tested-with-a-real-account).
  If you sign in with a code, please
  [report whether it worked](https://github.com/parry-jack/pileus/issues/new?template=tested.yml).
- The session file works like a password: anyone who has it is signed in to your account.
- Keep another copy of photos you cannot lose.

[More about the risks and limits](docs/before.md)

## Python

```sh
pip install pileus
```

```python
from pileus import ICloud

with ICloud.open("session.json") as icloud:
    personal, shared = icloud.photos.personal_library(), icloud.photos.shared_library()
    photo = personal.upload("IMG_0001.JPG").photo_id
    personal.attach_raw(photo, "IMG_0001.DNG", width=6000, height=4000)
    if shared:
        personal.move([photo], to=shared)  # the RAW moves with it
```

Needs Python 3.12 or later. [How to sign in](docs/sign-in.md)

## Rust

```sh
cargo add pileus
```

```rust,no_run
use std::time::Duration;

use pileus::photos::{RawUpload, Upload, UploadOutcome};
use pileus::{ICloud, Session};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let icloud = ICloud::restore(Session::from_json(&std::fs::read_to_string("session.json")?)?)?;
    let photos = icloud.photos();
    let personal = photos.personal_library().await?;
    let shared = photos.shared_library().await?.ok_or("there is no Shared Library")?;

    let outcome = personal.upload(Upload::from_path("IMG_0001.JPG").await?).await?;
    let id = outcome.photo_id().clone();
    if let UploadOutcome::Created(job) = outcome {
        job.wait(Duration::from_secs(300)).await?;
    }
    personal.attach_raw(&id, RawUpload::from_path("IMG_0001.DNG", 6000, 4000).await?).await?;
    personal.move_to(&shared, &[id]).await.into_result()?; // the RAW moves with it
    Ok(())
}
```

Needs Rust 1.93 or later, and [Tokio](https://tokio.rs). There are three complete programs:
[`sign_in`](crates/pileus/examples/sign_in.rs), [`mirror`](crates/pileus/examples/mirror.rs) and
[`upload`](crates/pileus/examples/upload.rs).

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) and the [code of conduct](CODE_OF_CONDUCT.md). Report security problems
[in private](SECURITY.md), not in an issue.

## Licence

Copyright 2026 The Pileus authors. [LGPL-3.0-or-later](COPYING.LESSER), without any warranty.

Programs under other licences may use Pileus, as long as their users can replace it with a changed version (section 4 of the
licence). A Rust program has the library compiled in, so it has to come with its source or object files. For a Python program it is
enough that the package can be replaced.

Pileus builds on [the work of others](THIRD_PARTY.md). It is not affiliated with or endorsed by Apple Inc. iCloud and iCloud
Photos are trademarks of Apple Inc.
