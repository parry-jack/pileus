//! iCloud Photos: the two libraries of an account and their photos.

// A library is a CloudKit zone: `PrimarySync` is the personal library, `SharedSync-…` the Shared Library. The Shared
// Library is in the private database if the account created it, and in the shared one if it joined. A photo is two
// records: a `CPLMaster` with the files, and a `CPLAsset` with what people see and edit.

mod albums;
mod batch;
mod changing;
mod details;
mod download;
mod fingerprint;
mod library;
mod raw;
mod records;
mod upload;

use std::fmt;
use std::sync::Arc;

pub use albums::{Album, AlbumId};
pub use batch::BatchOutcome;
pub use details::Location;
pub use download::Download;
pub use fingerprint::{Fingerprint, Fingerprinter};
pub use library::{Library, LibraryKind};
pub use raw::{RawUpload, raw_type_id};
pub use records::{AlbumInfo, Asset, Change, ChangePage, FileInfo, Master, Photo, PhotoFile, PhotoId, SyncToken};
pub use upload::{FileBody, Upload, UploadJob, UploadOutcome, UploadStatus};

use crate::client::Client;
use crate::cloudkit::{Database, list_zones};
use crate::error::{Error, ErrorKind, Result};

/// The CloudKit container of iCloud Photos.
const CONTAINER: &str = "com.apple.photos.cloud";

/// The photos of one account, from [`ICloud::photos`](crate::ICloud::photos).
#[derive(Clone)]
pub struct Photos {
    client: Arc<Client>,
}

impl Photos {
    pub(crate) fn new(client: Arc<Client>) -> Self {
        Self { client }
    }

    /// Lists the libraries: the personal one, then the Shared Library if there is one.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::ServiceClosed`] if the account has no iCloud Photos, or iCloud on the web is turned off.
    pub async fn libraries(&self) -> Result<Vec<Library>> {
        let mut libraries = self.list(Database::Private).await?;
        libraries.extend(self.list(Database::Shared).await?);
        libraries.sort_by_key(|library| library.kind() == LibraryKind::Shared);
        Ok(libraries)
    }

    /// Returns the personal library.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::ServiceClosed`] if the account has no iCloud Photos, or iCloud on the web is turned off.
    pub async fn personal_library(&self) -> Result<Library> {
        let libraries = self.list(Database::Private).await?;
        let personal = libraries.into_iter().find(|library| library.kind() == LibraryKind::Personal);
        personal.ok_or_else(|| Error::new(ErrorKind::ServiceClosed, LIST))
    }

    /// Returns the Shared Library, or `None` if this account has not created or joined one.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::ServiceClosed`] if the account has no iCloud Photos, or iCloud on the web is turned off.
    pub async fn shared_library(&self) -> Result<Option<Library>> {
        Ok(self.libraries().await?.into_iter().find(|library| library.kind() == LibraryKind::Shared))
    }

    async fn list(&self, database: Database) -> Result<Vec<Library>> {
        let zones = list_zones(&self.client, LIST, CONTAINER, database).await?;
        let account_id = self.client.account_id().await?;
        Ok(zones.into_iter().filter_map(|zone| Library::new(zone, &account_id)).collect())
    }
}

const LIST: &str = "list the libraries";

impl fmt::Debug for Photos {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Photos").finish_non_exhaustive()
    }
}
