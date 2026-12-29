//! Attached RAWs.
//!
//! Uploads cannot have a RAW, but Photos keeps a JPEG and its RAW as one photo, with some additional fields of the
//! master. This writes the same fields. The RAW then shows up on every device, and moves with the photo.

use std::ffi::OsStr;
use std::io;
use std::path::Path;

use futures_util::TryStreamExt;
use serde_json::json;

use super::changing::Failed;
use super::fingerprint::Fingerprint;
use super::library::{Library, not_found};
use super::records::{FileInfo, MASTER, PhotoFile, PhotoId, STATE_FIELDS, is_here};
use super::upload::{FileBody, SentFile, send_file};
use crate::cloudkit::Operation;
use crate::error::{Error, ErrorKind, Result};

const ATTACH: &str = "attach a RAW";
const COPY: &str = "copy a RAW";
const RAW_ADDRESS_FIELD: &str = "resOriginalAltRes";
/// The RAW that a photo has.
const RAW_FIELDS: [&str; 6] = [
    "resOriginalAltFileType",
    "resOriginalAltFileSize",
    "resOriginalAltFingerprint",
    "resOriginalAltWidth",
    "resOriginalAltHeight",
    RAW_ADDRESS_FIELD,
];

/// The type identifiers of RAW files by extension, from icloudpd (see `THIRD_PARTY.md`). Only one of them has been
/// tested with a real account.
const TYPES: [(&str, &str); 11] = [
    ("arw", "com.sony.arw-raw-image"),
    ("cr2", "com.canon.cr2-raw-image"),
    ("cr3", "com.canon.cr3-raw-image"),
    ("crw", "com.canon.crw-raw-image"),
    ("dng", "com.adobe.raw-image"),
    ("nef", "com.nikon.raw-image"),
    ("nrw", "com.nikon.nrw-raw-image"),
    ("orf", "com.olympus.raw-image"),
    ("pef", "com.pentax.raw-image"),
    ("raf", "com.fuji.raw-image"),
    ("rw2", "com.panasonic.rw2-raw-image"),
];

/// Returns the type identifier for the extension of a RAW file, such as `com.adobe.raw-image` for `dng`. Case is
/// ignored.
///
/// ```
/// use pileus::photos::raw_type_id;
///
/// assert_eq!(raw_type_id("DNG"), Some("com.adobe.raw-image"));
/// assert_eq!(raw_type_id("jpg"), None);
/// ```
pub fn raw_type_id(extension: &str) -> Option<&'static str> {
    TYPES.iter().find(|(ending, _)| extension.eq_ignore_ascii_case(ending)).map(|(_, type_id)| *type_id)
}

/// The extension for the type identifier of a RAW file.
pub(super) fn raw_extension(type_id: &str) -> Option<&'static str> {
    TYPES.iter().find(|(_, known)| *known == type_id).map(|(ending, _)| *ending)
}

/// A RAW to attach to a photo.
#[derive(Debug)]
pub struct RawUpload {
    type_id: String,
    width: u32,
    height: u32,
    body: FileBody,
}

impl RawUpload {
    /// `type_id` is the uniform type identifier, see [`raw_type_id`].
    ///
    /// `width` and `height` are the pixels of the RAW, not of the picture, which may be cropped. They are those of the
    /// sensor: the longer side is the width, even for a portrait photo. They are not checked.
    pub fn new(type_id: impl Into<String>, width: u32, height: u32, body: FileBody) -> Self {
        Self { type_id: type_id.into(), width, height, body }
    }

    /// A local file, with its type derived from the extension. For `width` and `height` see [`new`](Self::new).
    ///
    /// This reads the file once to calculate its fingerprint, so that a RAW that is already attached is not sent again.
    /// If the file changes before the upload, that fails with [`ErrorKind::FingerprintMismatch`].
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Io`] if it cannot be read, and [`ErrorKind::InvalidInput`] if [`raw_type_id`] does not know the
    /// extension.
    pub async fn from_path(path: impl AsRef<Path>, width: u32, height: u32) -> Result<Self> {
        let path = path.as_ref();
        let type_id = path.extension().and_then(OsStr::to_str).and_then(raw_type_id);
        let type_id = type_id.ok_or_else(|| Error::invalid(ATTACH, "the extension is not that of a known RAW type"))?;
        let fingerprint = Fingerprint::of_path(path).await?;
        Ok(Self::new(type_id, width, height, FileBody::from_path(path).await?.expect_fingerprint(fingerprint)))
    }

    fn check(&self, operation: &'static str) -> Result<()> {
        if self.type_id.is_empty() || self.width == 0 || self.height == 0 {
            return Err(Error::invalid(operation, "a RAW needs a type, a width and a height"));
        }
        self.body.check(operation)
    }
}

impl Library {
    /// Attaches a RAW to a photo. It moves and gets deleted together with the photo.
    ///
    /// If the photo has the same RAW already, this succeeds without a change. Without an [expected
    /// fingerprint](FileBody::expect_fingerprint), the RAW has to be sent to find out.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::AlreadyExists`] if the photo has another RAW, and [`ErrorKind::NotFound`] if the photo is not in
    /// this library.
    pub async fn attach_raw(&self, id: &PhotoId, raw: RawUpload) -> Result<()> {
        raw.check(ATTACH)?;
        if self.has_raw(ATTACH, id, raw.body.size(), raw.body.expected()).await? == Presence::Same {
            return Ok(());
        }
        self.send_raw(ATTACH, id, raw).await
    }

    /// Attaches a copy of a RAW that is a separate photo in this library to another photo. The separate photo stays.
    ///
    /// The RAW is downloaded and uploaded again, without storing it.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::InvalidInput`] if `from` is not a RAW, and the errors of [`attach_raw`](Self::attach_raw).
    pub async fn copy_raw(&self, from: &PhotoId, to: &PhotoId) -> Result<()> {
        if from == to {
            return Err(Error::invalid(COPY, "both are the same photo"));
        }
        let info = self.photo_for(COPY, from).await?.and_then(|photo| photo.original).ok_or_else(|| not_found(COPY))?;
        let type_id = info.type_id.clone().filter(|type_id| type_id.ends_with("raw-image"));
        let type_id = type_id.ok_or_else(|| Error::invalid(COPY, "the photo is not a RAW"))?;
        if self.has_raw(COPY, to, info.size, info.fingerprint).await? == Presence::Same {
            return Ok(());
        }
        let (width, height) =
            info.dimensions.ok_or_else(|| Error::unexpected(COPY, "the size of the RAW is missing"))?;

        let download = self.start_download(COPY, from, PhotoFile::Original).await?;
        let mut body = FileBody::from_stream(info.size, download.map_err(io::Error::other));
        if let Some(fingerprint) = info.fingerprint {
            body = body.expect_fingerprint(fingerprint);
        }
        self.send_raw(COPY, to, RawUpload::new(type_id, width, height, body)).await
    }

    /// Whether a photo has this RAW already.
    async fn has_raw(
        &self,
        operation: &'static str,
        id: &PhotoId,
        size: u64,
        fingerprint: Option<Fingerprint>,
    ) -> Result<Presence> {
        let photo = self.photo_for(operation, id).await?.ok_or_else(|| not_found(operation))?;
        compare(operation, photo.raw.as_ref(), size, fingerprint)
    }

    async fn send_raw(&self, operation: &'static str, id: &PhotoId, raw: RawUpload) -> Result<()> {
        let RawUpload { type_id, width, height, body } = raw;
        let zone = self.zone();
        let url = zone.upload_url(operation, MASTER, id.master_id(), RAW_ADDRESS_FIELD).await?;
        let sent = send_file(zone.client(), operation, &url, body).await?;
        // These values are written to the photo, and Apple does not check them.
        if !sent.is_confirmed {
            return Err(Error::unexpected(operation, "the receipt has no size or no fingerprint"));
        }
        let number = |value: u64| json!({ "value": value, "type": "INT64" });
        let text = |value: &str| json!({ "value": value, "type": "STRING" });
        let fields = json!({
            "resOriginalAltFileType": text(&type_id),
            "resOriginalAltFileSize": number(sent.size),
            "resOriginalAltWidth": number(width.into()),
            "resOriginalAltHeight": number(height.into()),
            "resOriginalAltFingerprint": text(&sent.fingerprint.to_string()),
            RAW_ADDRESS_FIELD: { "value": sent.receipt, "type": "ASSETID" },
        });
        let mut attempts = zone.client().attempts();
        loop {
            match self.write_raw(operation, id, &sent, &fields).await {
                Ok(()) => return Ok(()),
                Err(failed) => failed.pause(&mut attempts).await?,
            }
        }
    }

    /// Changes the master, unless the photo got another RAW during the upload.
    async fn write_raw(
        &self,
        operation: &'static str,
        id: &PhotoId,
        sent: &SentFile,
        fields: &serde_json::Value,
    ) -> Result<(), Failed> {
        let zone = self.zone();
        let _guard = zone.client().changes.lock().await;
        let fields_to_see: Vec<_> = RAW_FIELDS.into_iter().chain(STATE_FIELDS).collect();
        let records = zone.lookup(operation, &[id.master_id()], &fields_to_see).await.map_err(Failed::before_change)?;
        let master = records.find(id.master_id()).map_err(Failed::before_change)?.filter(|record| is_here(record));
        let master = master.ok_or_else(|| Failed::before_change(not_found(operation)))?;
        let raw = FileInfo::read(master, PhotoFile::Raw.prefix());
        if raw.is_none() && RAW_FIELDS.iter().any(|field| !master.field(field).is_null()) {
            let error = Error::new(ErrorKind::AlreadyExists, operation);
            return Err(Failed::before_change(error.with_detail("the photo has a RAW that cannot be read")));
        }
        let presence = compare(operation, raw.as_ref(), sent.size, Some(sent.fingerprint));
        if presence.map_err(Failed::before_change)? == Presence::Same {
            return Ok(());
        }
        let update = vec![Operation::update(master, MASTER, fields)];
        let records = zone.modify(operation, update, true).await.map_err(Failed::during_change)?;
        records.get(id.master_id()).map(drop).map_err(Failed::during_change)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Presence {
    Same,
    /// There is none, or it cannot be compared yet.
    Unknown,
}

/// Compares the RAW of a photo with a new one.
fn compare(
    operation: &'static str,
    present: Option<&FileInfo>,
    size: u64,
    fingerprint: Option<Fingerprint>,
) -> Result<Presence> {
    let Some(present) = present else { return Ok(Presence::Unknown) };
    match fingerprint {
        Some(_) if present.fingerprint == fingerprint => Ok(Presence::Same),
        None if present.size == size => Ok(Presence::Unknown),
        _ => Err(Error::new(ErrorKind::AlreadyExists, operation).with_detail("the photo has another RAW")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_raw_is_the_same_or_another_one() {
        let info = |fingerprint| FileInfo { type_id: None, size: 5, fingerprint, dimensions: None };
        let (one, two) = (Fingerprint::of(b"one"), Fingerprint::of(b"two"));
        let present = info(Some(one));
        let kind = |result: Result<Presence>| result.map_err(|error| error.kind());
        let another = Err(ErrorKind::AlreadyExists);
        assert_eq!(kind(compare("test", None, 5, Some(one))), Ok(Presence::Unknown));
        assert_eq!(kind(compare("test", Some(&present), 5, Some(one))), Ok(Presence::Same));
        assert_eq!(kind(compare("test", Some(&present), 5, Some(two))), another);
        assert_eq!(kind(compare("test", Some(&present), 5, None)), Ok(Presence::Unknown));
        assert_eq!(kind(compare("test", Some(&present), 6, None)), another);
        assert_eq!(kind(compare("test", Some(&info(None)), 5, Some(one))), another);
    }

    #[test]
    fn a_type_says_its_ending() {
        let extension = |type_id: Option<&str>| {
            let type_id = type_id.map(str::to_owned);
            FileInfo { type_id, size: 5, fingerprint: None, dimensions: None }.extension()
        };
        assert_eq!(extension(raw_type_id("DNG")), Some("dng"));
        assert_eq!(extension(Some("public.jpeg")), Some("jpg"));
        assert_eq!((extension(Some("public.data")), extension(None)), (None, None));
    }

    #[tokio::test]
    async fn the_ending_says_what_it_is() {
        for (path, expected) in [("IMG_0001.JPG", ErrorKind::InvalidInput), ("/nowhere/IMG_0001.DNG", ErrorKind::Io)] {
            assert_eq!(RawUpload::from_path(path, 1, 1).await.unwrap_err().kind(), expected);
        }
    }
}
