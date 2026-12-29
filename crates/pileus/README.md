# Pileus

An iCloud Photos client. With your own Apple Account it can:

- sign in with a password, and a code or a security key
- list the personal library and the Shared Library, and fetch what changed since the last time
- download originals, RAWs, Live Photo videos and edited versions
- upload and delete photos, move them to the Shared Library, and attach RAWs
- set favorites, captions and locations
- create and rename albums, add photos to them, and follow their changes

**[Reference](https://docs.rs/pileus)** · [Guide](https://parry-jack.github.io/pileus/) ·
[Changelog](https://parry-jack.github.io/pileus/changelog/) ·
[Python package](https://github.com/parry-jack/pileus/tree/main/bindings/python)

## Before you use it

- Pileus uses the private API behind icloud.com and identifies itself as Safari. Apple can change that API at any time.
- Apple's terms forbid automated use that disrupts the service, and Apple can suspend an account.
- Signing in with a verification code has not been tested with Apple, only with a simulated iCloud. Signing in with a security key
  and most other calls have been [tested with a real account](https://github.com/parry-jack/pileus/blob/main/DESIGN.md#tested-with-a-real-account).
  If you sign in with a code, please
  [report whether it worked](https://github.com/parry-jack/pileus/issues/new?template=tested.yml).
- Keep another copy of photos you cannot lose.

[More about the risks and limits](https://parry-jack.github.io/pileus/before/)

## Example

Upload a picture, attach its RAW, and move both to the Shared Library:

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

After the move, uploading the same file again creates a second photo. If your program can run twice, store the id, as the
[`upload` example](https://github.com/parry-jack/pileus/blob/main/crates/pileus/examples/upload.rs) does.

The [`sign_in` example](https://github.com/parry-jack/pileus/blob/main/crates/pileus/examples/sign_in.rs) creates
`session.json`. **That file works like a password**: anyone who has it is signed in to the account.

Pileus needs Rust 1.93 or later, and [Tokio](https://tokio.rs).

## Licence

LGPL-3.0-or-later, without any warranty. Programs under other licences may use it, as long as their users can replace it with a
changed version: section 4 of the licence says how.

Pileus is not affiliated with or endorsed by Apple Inc. iCloud and iCloud Photos are trademarks of Apple Inc.
