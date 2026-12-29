//! Converts photos and changes to dictionaries. `_types.py` converts those to dataclasses.

use jiff::Timestamp;
use pileus::photos::{self, Change};
use pyo3::prelude::*;

#[derive(IntoPyObject)]
pub(crate) struct FileInfo {
    type_id: Option<String>,
    extension: Option<&'static str>,
    size: u64,
    fingerprint: Option<String>,
    dimensions: Option<(u32, u32)>,
}

impl From<&photos::FileInfo> for FileInfo {
    fn from(info: &photos::FileInfo) -> Self {
        Self {
            type_id: info.type_id.clone(),
            extension: info.extension(),
            size: info.size,
            fingerprint: info.fingerprint.map(|fingerprint| fingerprint.to_string()),
            dimensions: info.dimensions,
        }
    }
}

fn info(info: Option<&photos::FileInfo>) -> Option<FileInfo> {
    info.map(Into::into)
}

/// Latitude and longitude.
fn degrees(location: Option<photos::Location>) -> Option<(f64, f64)> {
    location.map(|location| (location.latitude(), location.longitude()))
}

/// Milliseconds since 1970. The conversions of PyO3 fail for years that Apple can send.
fn milliseconds(time: Option<Timestamp>) -> Option<i64> {
    time.map(Timestamp::as_millisecond)
}

#[derive(IntoPyObject)]
pub(crate) struct Photo {
    asset_id: String,
    master_id: String,
    filename: Option<String>,
    captured_at: Option<i64>,
    added_at: Option<i64>,
    caption: Option<String>,
    location: Option<(f64, f64)>,
    is_favorite: bool,
    is_hidden: bool,
    is_edited: bool,
    original: Option<FileInfo>,
    raw: Option<FileInfo>,
    live_video: Option<FileInfo>,
    edited: Option<FileInfo>,
    edited_video: Option<FileInfo>,
}

impl From<photos::Photo> for Photo {
    fn from(photo: photos::Photo) -> Self {
        Self {
            asset_id: photo.id.asset_id().into(),
            master_id: photo.id.master_id().into(),
            captured_at: milliseconds(photo.captured_at),
            added_at: milliseconds(photo.added_at),
            location: degrees(photo.location),
            is_favorite: photo.is_favorite,
            is_hidden: photo.is_hidden,
            is_edited: photo.is_edited,
            original: info(photo.original.as_ref()),
            raw: info(photo.raw.as_ref()),
            live_video: info(photo.live_video.as_ref()),
            edited: info(photo.edited.as_ref()),
            edited_video: info(photo.edited_video.as_ref()),
            filename: photo.filename,
            caption: photo.caption,
        }
    }
}

#[derive(IntoPyObject)]
pub(crate) struct Asset {
    kind: &'static str,
    asset_id: String,
    master_id: String,
    captured_at: Option<i64>,
    added_at: Option<i64>,
    caption: Option<String>,
    location: Option<(f64, f64)>,
    is_favorite: bool,
    is_hidden: bool,
    is_deleted: bool,
    is_edited: bool,
    edited: Option<FileInfo>,
    edited_video: Option<FileInfo>,
}

#[derive(IntoPyObject)]
pub(crate) struct Master {
    kind: &'static str,
    id: String,
    filename: Option<String>,
    original: Option<FileInfo>,
    raw: Option<FileInfo>,
    live_video: Option<FileInfo>,
}

#[derive(IntoPyObject)]
pub(crate) struct AlbumInfo {
    kind: &'static str,
    id: String,
    name: Option<String>,
    is_deleted: bool,
}

#[derive(IntoPyObject)]
pub(crate) struct PhotoInAlbum {
    kind: &'static str,
    album_id: String,
    asset_id: String,
}

#[derive(IntoPyObject)]
pub(crate) struct OtherRecord {
    kind: &'static str,
    record_id: String,
}

/// Python distinguishes them by `kind`.
#[derive(IntoPyObject)]
pub(crate) enum ChangedRecord {
    Asset(Asset),
    Master(Master),
    Album(AlbumInfo),
    PhotoInAlbum(PhotoInAlbum),
    Other(OtherRecord),
}

impl From<Change> for ChangedRecord {
    fn from(change: Change) -> Self {
        match change {
            Change::Asset(asset) => Self::Asset(Asset {
                kind: "asset",
                asset_id: asset.id.asset_id().into(),
                master_id: asset.id.master_id().into(),
                captured_at: milliseconds(asset.captured_at),
                added_at: milliseconds(asset.added_at),
                location: degrees(asset.location),
                is_favorite: asset.is_favorite,
                is_hidden: asset.is_hidden,
                is_deleted: asset.is_deleted,
                is_edited: asset.is_edited,
                edited: info(asset.edited.as_ref()),
                edited_video: info(asset.edited_video.as_ref()),
                caption: asset.caption,
            }),
            Change::Master(master) => Self::Master(Master {
                kind: "master",
                original: info(master.original.as_ref()),
                raw: info(master.raw.as_ref()),
                live_video: info(master.live_video.as_ref()),
                id: master.id,
                filename: master.filename,
            }),
            Change::Album(album) => Self::Album(AlbumInfo {
                kind: "album",
                id: album.id.as_str().into(),
                name: album.name,
                is_deleted: album.is_deleted,
            }),
            Change::AddedToAlbum { album_id, asset_id, .. } => Self::PhotoInAlbum(PhotoInAlbum {
                kind: "added_to_album",
                album_id: album_id.as_str().into(),
                asset_id,
            }),
            Change::RemovedFromAlbum { album_id, asset_id, .. } => Self::PhotoInAlbum(PhotoInAlbum {
                kind: "removed_from_album",
                album_id: album_id.as_str().into(),
                asset_id,
            }),
            Change::Removed { record_id, .. } => Self::Other(OtherRecord { kind: "removed", record_id }),
            Change::Unreadable { record_id, .. } => Self::Other(OtherRecord { kind: "unreadable", record_id }),
            // A kind added to the library later.
            _ => Self::Other(OtherRecord { kind: "unreadable", record_id: String::new() }),
        }
    }
}
