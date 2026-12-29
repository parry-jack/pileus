//! A photo library: reading, downloading and uploading.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use super::albums::{ALBUM, IN_ALBUM};
use super::batch::Batch;
use super::download::Download;
use super::records::{
    ALBUM_FIELDS, ASSET, ChangePage, FileInfo, MASTER, PHOTO_FIELDS, Photo, PhotoFile, PhotoId, SyncToken, is_here,
    read_asset, read_change, read_master,
};
use super::upload::{Upload, UploadOutcome, upload};
use crate::cloudkit::{Database, MAX_RECORDS, Records, Zone};
use crate::error::{Error, ErrorKind, Result};

const PERSONAL: &str = "PrimarySync";
const SHARED_PREFIX: &str = "SharedSync-";
/// The number of photos in one request. With two records each, this is the limit of CloudKit.
pub(super) const MAX_PHOTOS: usize = MAX_RECORDS / 2;

/// A photo library. This is a handle, cheap to clone. Two of them are equal if they are the same library of the same
/// account.
///
/// # Retries
///
/// All calls are safe to repeat: work that is already done counts as success. The exception is [`upload`](Self::upload)
/// of a file whose photo was moved or deleted.
///
/// The library itself retries reads after every [transient](crate::Error::is_transient) error. It retries changes only
/// if they were certainly not made: after [`ErrorKind::Busy`] and [`ErrorKind::Conflict`], or if the request was not
/// sent. The [`RetryPolicy`](crate::RetryPolicy) says how often.
///
/// It never retries the transfer of a file. If an upload or a [`Download`] breaks off, repeat the call.
#[derive(Clone)]
pub struct Library {
    zone: Arc<Zone>,
    kind: LibraryKind,
    account_id: String,
}

/// The kind of a library.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum LibraryKind {
    /// The library of this account.
    Personal,
    /// The iCloud Shared Photo Library.
    Shared,
}

impl PartialEq for Library {
    fn eq(&self, other: &Self) -> bool {
        self.identity() == other.identity()
    }
}

impl Eq for Library {}

impl Hash for Library {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.identity().hash(state);
    }
}

/// Without the id and the owner, which identify the account.
impl fmt::Debug for Library {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Library").field("kind", &self.kind).finish_non_exhaustive()
    }
}

impl Library {
    /// Returns `None` if the zone is not a photo library.
    pub(super) fn new(zone: Zone, account_id: &str) -> Option<Self> {
        let kind = match zone.name() {
            PERSONAL => LibraryKind::Personal,
            name if name.starts_with(SHARED_PREFIX) => LibraryKind::Shared,
            _ => return None,
        };
        Some(Self { zone: Arc::new(zone), kind, account_id: account_id.to_owned() })
    }

    pub(super) fn zone(&self) -> &Arc<Zone> {
        &self.zone
    }

    pub(super) fn is_same_account(&self, other: &Self) -> bool {
        self.account_id == other.account_id
    }

    fn identity(&self) -> (&str, Database, &str, &str) {
        (&self.account_id, self.zone.database, self.zone.owner(), self.zone.name())
    }

    /// The id of the library, which never changes. Store a [`SyncToken`] under it.
    pub fn id(&self) -> &str {
        self.zone.name()
    }

    /// Whether this is the personal library or the Shared Library.
    pub fn kind(&self) -> LibraryKind {
        self.kind
    }

    /// Whether this account created the library. `false` for a Shared Library it has joined.
    pub fn is_owner(&self) -> bool {
        self.zone.database == Database::Private
    }

    /// Returns a page of about two hundred changes since a token, or without one of everything in the library.
    ///
    /// ```no_run
    /// # async fn example(library: &pileus::photos::Library) -> pileus::Result<()> {
    /// use pileus::photos::Change;
    ///
    /// let mut token = None;
    /// loop {
    ///     let page = library.changes(token.as_ref()).await?;
    ///     for change in page.changes {
    ///         if let Change::Asset(asset) = change {
    ///             println!("{:?}", asset.captured_at);
    ///         }
    ///     }
    ///     token = Some(page.next_token);
    ///     if !page.has_more {
    ///         break;
    ///     }
    /// }
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// [`ErrorKind::SyncTokenExpired`] if Apple no longer accepts the token. Start again without one.
    pub async fn changes(&self, since: Option<&SyncToken>) -> Result<ChangePage> {
        let since = since.map(SyncToken::as_str);
        let mut types = vec![MASTER, ASSET];
        let mut fields = PHOTO_FIELDS.to_vec();
        if self.kind == LibraryKind::Personal {
            types.extend([ALBUM, IN_ALBUM]);
            fields.extend(ALBUM_FIELDS);
        }
        let page = self.zone.changes("read the changes", since, &types, &fields).await;
        let page = page.map_err(|error| match error.kind() {
            ErrorKind::Refused if since.is_some() => error.with_kind(ErrorKind::SyncTokenExpired),
            // Only with a token: otherwise a caller that starts again would never finish.
            ErrorKind::SyncTokenExpired if since.is_none() => error.with_kind(ErrorKind::UnexpectedAnswer),
            _ => error,
        })?;
        Ok(ChangePage {
            changes: page.records.iter().filter_map(|record| read_change(record, self.kind)).collect(),
            next_token: page.token.into(),
            has_more: page.has_more,
        })
    }

    /// Looks up a photo. Returns `None` if it is not in this library, or is in Recently Deleted.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::NotFound`] if the library itself is gone.
    pub async fn photo(&self, id: &PhotoId) -> Result<Option<Photo>> {
        self.photo_for(LOOK_UP, id).await
    }

    pub(super) async fn photo_for(&self, operation: &'static str, id: &PhotoId) -> Result<Option<Photo>> {
        Ok(self.photos_for(operation, std::slice::from_ref(id)).await?.remove(id))
    }

    /// Looks up photos. Those that are not in this library, or are in Recently Deleted, are left out.
    ///
    /// # Errors
    ///
    /// Those of [`photo`](Self::photo). An error about one photo fails the whole call, so a photo that is left out is
    /// not in this library.
    pub async fn photos(&self, ids: &[PhotoId]) -> Result<HashMap<PhotoId, Photo>> {
        self.photos_for(LOOK_UP, ids).await
    }

    async fn photos_for(&self, operation: &'static str, ids: &[PhotoId]) -> Result<HashMap<PhotoId, Photo>> {
        let mut photos = HashMap::new();
        for ids in Batch::new(ids).unique().chunks(MAX_PHOTOS) {
            let names = unique_names(ids.iter().flat_map(|id| [id.asset_id(), id.master_id()]));
            let records = self.zone.read_records(operation, &names, &PHOTO_FIELDS).await?;
            for id in ids {
                if let Some(photo) = read_photo(operation, id, &records)? {
                    photos.insert((*id).clone(), photo);
                }
            }
        }
        Ok(photos)
    }

    /// Starts the download of a file of a photo.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::NotFound`] if the photo is not in this library or has no such file. Photos in Recently Deleted can
    /// be downloaded.
    pub async fn download(&self, id: &PhotoId, file: PhotoFile) -> Result<Download> {
        self.start_download("download a file", id, file).await
    }

    pub(super) async fn start_download(
        &self,
        operation: &'static str,
        id: &PhotoId,
        file: PhotoFile,
    ) -> Result<Download> {
        let (name, prefix) = (file.record_name(id), file.prefix());
        let fields = ["FileType", "FileSize", "Fingerprint", "Width", "Height", "Res"];
        let fields = fields.map(|field| format!("{prefix}{field}"));
        let records = self.zone.read_records(operation, &[name], &fields.each_ref().map(String::as_str)).await?;
        let record = records.find(name)?.ok_or_else(|| not_found(operation))?;
        let Some(url) = record.field(&format!("{prefix}Res"))["downloadURL"].as_str() else {
            let is_listed = fields.iter().any(|field| !record.field(field).is_null());
            return Err(if is_listed {
                Error::unexpected(operation, "the download URL is missing")
            } else {
                not_found(operation)
            });
        };
        let info = FileInfo::read(record, prefix);
        let info = info.ok_or_else(|| Error::unexpected(operation, "the file size is missing"))?;
        // The name under which a browser would save the file.
        let url = url.replace("${f}", "photo");
        let client = self.zone.client();
        let response = client.fetch_file(operation, &url).await?;
        Ok(Download::new(operation, info, response, client.timeout()))
    }

    /// Uploads a file to the personal library. Apple then makes a photo of it, see [`UploadOutcome`].
    ///
    /// Uploading a file twice does not create a second photo, even under another name. **Apple only checks the personal
    /// library for this**: once the photo has been moved or deleted, the same file creates a second photo. Store the
    /// [`PhotoId`] before you move a photo, and check it with [`photo`](Self::photo) before you upload the file again.
    /// If the first photo is in Recently Deleted, the new one gets its name and its RAW.
    ///
    /// Before you delete your only other copy of a file, check that the photo exists and has the same
    /// [fingerprint](super::Fingerprint).
    ///
    /// # Errors
    ///
    /// [`ErrorKind::InvalidInput`] for the Shared Library, [`ErrorKind::UnsupportedFile`], [`ErrorKind::StorageFull`],
    /// and [`ErrorKind::Io`] if the file could not be read. After a transient error, repeat the call.
    pub async fn upload(&self, file: Upload) -> Result<UploadOutcome> {
        if self.kind != LibraryKind::Personal {
            return Err(Error::invalid("upload a file", "only the personal library accepts uploads"));
        }
        upload(self.zone.client(), self.zone.name(), file).await
    }
}

const LOOK_UP: &str = "look up photos";

pub(super) fn not_found(operation: &'static str) -> Error {
    Error::new(ErrorKind::NotFound, operation)
}

/// Each name once, in the given order. CloudKit refuses duplicates.
pub(super) fn unique_names<'a>(names: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    let mut seen = HashSet::new();
    names.filter(|name| seen.insert(*name)).collect()
}

/// Returns `None` if the asset is not here, or is in Recently Deleted. Anything unusual is an error, since a caller
/// might delete its copy of a missing photo.
fn read_photo(operation: &'static str, id: &PhotoId, records: &Records) -> Result<Option<Photo>> {
    let unexpected = |what| Error::unexpected(operation, what);
    let Some(asset) = records.find(id.asset_id())?.filter(|record| is_here(record)) else { return Ok(None) };
    let asset = read_asset(asset).ok_or_else(|| unexpected("a photo cannot be read"))?;
    if asset.is_deleted {
        return Ok(None);
    }
    if asset.id != *id {
        return Err(unexpected("a photo belongs to another master"));
    }
    // Without its master, the photo still exists. It must not fail the lookup of the others.
    let master = records.find(id.master_id())?.filter(|record| is_here(record)).map(read_master);
    Ok(Some(Photo::from_halves(asset, master)))
}
