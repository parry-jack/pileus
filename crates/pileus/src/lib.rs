//! An iCloud Photos client. With a person's own Apple Account it can:
//!
//! - sign in with a password, and a code or a security key
//! - list the personal library and the Shared Library, and fetch what changed since the last time
//! - download originals, RAWs, Live Photo videos and edited versions
//! - upload and delete photos, move them to the Shared Library, and attach RAWs
//! - set favorites, captions and locations
//! - create and rename albums, add photos to them, and follow their changes
//!
//! Apple does not document this API and can change it at any time. Its terms forbid automated use that disrupts the
//! service, and Apple can suspend an account. This library is not affiliated with or endorsed by Apple Inc.
//!
//! # Example
//!
//! Upload a picture, attach its RAW, and move both to the Shared Library:
//!
//! ```no_run
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! use std::time::Duration;
//!
//! use pileus::photos::{RawUpload, Upload, UploadOutcome};
//! use pileus::{ICloud, Session};
//!
//! let icloud = ICloud::restore(Session::from_json(&std::fs::read_to_string("session.json")?)?)?;
//! let photos = icloud.photos();
//! let personal = photos.personal_library().await?;
//!
//! let shared = photos.shared_library().await?.ok_or("there is no Shared Library")?;
//!
//! let outcome = personal.upload(Upload::from_path("IMG_0001.JPG").await?).await?;
//! let id = outcome.photo_id().clone();
//! if let UploadOutcome::Created(job) = outcome {
//!     job.wait(Duration::from_secs(300)).await?;
//! }
//! personal.attach_raw(&id, RawUpload::from_path("IMG_0001.DNG", 6000, 4000).await?).await?;
//! personal.move_to(&shared, &[id]).await.into_result()?; // the RAW moves with it
//! # Ok(())
//! # }
//! ```
//!
//! After the move, uploading the same file again creates a second photo. If your program can run twice, store the
//! [`PhotoId`](photos::PhotoId), as the example `upload` does.
//!
//! # Signing in
//!
//! [`ICloud::sign_in`] returns a [`SignIn`]. The first time, Apple usually asks for a code or a security key. Store
//! [`ICloud::session`] afterwards, and use [`ICloud::restore`] the next time. The session works like a password.
//!
//! # Errors
//!
//! All calls return an [`Error`]. If [`Error::is_transient`], the same call can succeed later. All calls are safe to
//! repeat: work that is already done counts as success. The exception is [`upload`](photos::Library::upload) of a file
//! whose photo was moved or deleted, which creates a second photo.
//!
//! # Runtime and logs
//!
//! All `async` functions need a [Tokio](https://tokio.rs) runtime with time and I/O enabled. Dropping a future stops
//! the work locally, but Apple may still complete a request it has received. Each request is logged with
//! [`tracing`](https://docs.rs/tracing) at the level `DEBUG`, without URLs or names.
//!
//! The API uses types of these crates: `Timestamp` and `ZonedDateTime` from [`jiff`](https://docs.rs/jiff) 1.1 or later,
//! `Bytes` from [`bytes`](https://docs.rs/bytes) 1 and `Stream` from [`futures-core`](https://docs.rs/futures-core) 0.3.
//!
//! # Credits
//!
//! The sign-in is based on [Fuji]. The knowledge of the iCloud Photos API comes from [pyicloud] and [icloudpd]. All are
//! under the MIT licence.
//!
//! [Fuji]: https://github.com/muimidev/fuji
//! [pyicloud]: https://github.com/timlaing/pyicloud
//! [icloudpd]: https://github.com/icloud-photos-downloader/icloud_photos_downloader

mod auth;
mod client;
mod cloudkit;
mod error;
pub mod photos;
mod retry;
mod transport;

pub use auth::{CodeChallenge, CodeDelivery, PhoneNumber, SecurityKeyAssertion, SecurityKeyChallenge, Session, SignIn};
pub use client::{ICloud, ICloudBuilder, WebAccess};
pub use error::{Error, ErrorKind, Result};
pub use retry::RetryPolicy;
pub use transport::Endpoints;

// Runs the examples of the READMEs as doctests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
#[doc = include_str!("../../../README.md")]
mod pages {}
