//! Photos and changes, and how they are read from Apple's records.
//!
//! The meaning of the fields comes from pyicloud and icloudpd (see `THIRD_PARTY.md`), and from the requests of
//! icloud.com.

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use jiff::Timestamp;
use serde_json::{Value, json};

use super::albums::{ALBUM, AlbumId, IN_ALBUM, NAME, is_root_folder, is_there};
use super::details::{CAPTION, LOCATION, Location, read_location};
use super::fingerprint::Fingerprint;
use super::library::LibraryKind;
use super::raw::raw_extension;
use crate::cloudkit::Record;

pub(super) const ASSET: &str = "CPLAsset";
pub(super) const MASTER: &str = "CPLMaster";

pub(super) const CAPTURED_AT: &str = "assetDate";
pub(super) const IS_FAVORITE: &str = "isFavorite";
/// Set for photos in Recently Deleted.
pub(super) const IS_DELETED: &str = "isDeleted";
/// Set for photos that were deleted permanently.
pub(super) const IS_EXPUNGED: &str = "isExpunged";
/// Set on the record that stays in a library after a photo was moved out of it.
const IS_SPARSE: &str = "isSparsePrivateRecord";
/// The fields that tell whether a photo is in a library.
pub(super) const STATE_FIELDS: [&str; 4] = [IS_FAVORITE, IS_DELETED, IS_EXPUNGED, IS_SPARSE];

/// All fields that are read of a photo.
pub(super) const PHOTO_FIELDS: [&str; 37] = [
    "filenameEnc",
    "resOriginalFileType",
    "resOriginalFileSize",
    "resOriginalFingerprint",
    "resOriginalWidth",
    "resOriginalHeight",
    "resOriginalAltFileType",
    "resOriginalAltFileSize",
    "resOriginalAltFingerprint",
    "resOriginalAltWidth",
    "resOriginalAltHeight",
    "resOriginalVidComplFileType",
    "resOriginalVidComplFileSize",
    "resOriginalVidComplFingerprint",
    "resOriginalVidComplWidth",
    "resOriginalVidComplHeight",
    "masterRef",
    CAPTURED_AT,
    "addedDate",
    CAPTION,
    LOCATION,
    IS_FAVORITE,
    "isHidden",
    IS_DELETED,
    IS_EXPUNGED,
    "adjustmentType",
    "resJPEGFullFileType",
    "resJPEGFullFileSize",
    "resJPEGFullFingerprint",
    "resJPEGFullWidth",
    "resJPEGFullHeight",
    "resVidFullFileType",
    "resVidFullFileSize",
    "resVidFullFingerprint",
    "resVidFullWidth",
    "resVidFullHeight",
    IS_SPARSE,
];

/// The fields that are read of albums and the photos in them, besides those of [`PHOTO_FIELDS`].
pub(super) const ALBUM_FIELDS: [&str; 4] = [NAME, "albumType", "itemId", "containerId"];
/// The `albumType` of a folder.
const FOLDER: i64 = 3;

/// The ids of the two records of a photo.
///
/// The asset has what people see and edit, the master has the files. Two photos can share a master.
///
/// Albums, favorites, captions, locations and [`delete`](super::Library::delete) only use the id of the asset. If you
/// know only that one, `PhotoId::new(asset_id, "")` is enough for them.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PhotoId {
    asset_id: String,
    master_id: String,
}

impl PhotoId {
    /// Creates an id from the values of [`asset_id`](Self::asset_id) and [`master_id`](Self::master_id).
    pub fn new(asset_id: impl Into<String>, master_id: impl Into<String>) -> Self {
        Self { asset_id: asset_id.into(), master_id: master_id.into() }
    }

    /// The id of the asset. Safe to use as a file name if it came from this library.
    pub fn asset_id(&self) -> &str {
        &self.asset_id
    }

    /// The id of the master. It can contain a `/`.
    pub fn master_id(&self) -> &str {
        &self.master_id
    }
}

/// The position up to which changes were read. See [`Library::changes`](super::Library::changes).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SyncToken(String);

impl SyncToken {
    /// The token as text, to store it. `SyncToken::from` turns the text back into a token.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for SyncToken {
    fn from(token: String) -> Self {
        Self(token)
    }
}

impl From<&str> for SyncToken {
    fn from(token: &str) -> Self {
        Self(token.to_owned())
    }
}

/// One page of changes.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ChangePage {
    /// In the order Apple returns them.
    pub changes: Vec<Change>,
    /// The token to continue from. Store it after handling the changes of this page.
    pub next_token: SyncToken,
    /// Whether there are more pages.
    pub has_more: bool,
}

/// A change to one record. The asset and the master of a photo come separately, in any order, and one can come without
/// the other.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Change {
    /// A new or changed asset.
    Asset(Asset),
    /// A new or changed master.
    Master(Master),
    /// A new, renamed or deleted album, or one whose photos changed: Apple returns the album too when a photo is added or
    /// removed. Compare the name to notice a rename. Albums are only in the personal library, and folders are left out.
    Album(AlbumInfo),
    /// A photo that is in an album. This is also reported if only its place in the album changed.
    #[non_exhaustive]
    AddedToAlbum {
        /// The album.
        album_id: AlbumId,
        /// The id of the asset. The photo can be in either library.
        asset_id: String,
    },
    /// A photo that was removed from an album. If the album was deleted, only the album is reported.
    #[non_exhaustive]
    RemovedFromAlbum {
        /// The album.
        album_id: AlbumId,
        /// The id of the asset. The photo can be in either library.
        asset_id: String,
    },
    /// A record that is gone, for example because the photo was moved to the Shared Library.
    #[non_exhaustive]
    Removed {
        /// The id of an asset, a master or an album.
        record_id: String,
    },
    /// A record that could not be parsed.
    #[non_exhaustive]
    Unreadable {
        /// The id of the record. It can be empty.
        record_id: String,
    },
}

/// What people see and edit of a photo.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Asset {
    /// The ids of this record and of its master.
    pub id: PhotoId,
    /// When the photo was taken.
    pub captured_at: Option<Timestamp>,
    /// When it was added to the library.
    pub added_at: Option<Timestamp>,
    /// The caption. In a Shared Library, others can change it.
    pub caption: Option<String>,
    /// Where the photo was taken. Also `None` if Apple's value cannot be read.
    pub location: Option<Location>,
    /// In a Shared Library, everyone shares the same favorites.
    pub is_favorite: bool,
    /// It is in the Hidden album.
    pub is_hidden: bool,
    /// It is in Recently Deleted.
    pub is_deleted: bool,
    /// It has edits.
    pub is_edited: bool,
    /// The picture with the edits applied, if Apple has it.
    pub edited: Option<FileInfo>,
    /// The video with the edits applied, if Apple has it.
    pub edited_video: Option<FileInfo>,
}

/// The files of a photo.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Master {
    /// The id of this record.
    pub id: String,
    /// The name the original was uploaded with, made safe to join to a path on every system.
    ///
    /// Others choose the names in a Shared Library. So folders, control characters and bidirectional control characters
    /// are removed, characters and names that Windows reserves are changed, and the name is cut to 200 bytes. It is not
    /// unique.
    pub filename: Option<String>,
    /// The picture or video as uploaded.
    pub original: Option<FileInfo>,
    /// The attached RAW.
    pub raw: Option<FileInfo>,
    /// The video of a Live Photo.
    pub live_video: Option<FileInfo>,
}

/// What the changes say about an album.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct AlbumInfo {
    /// The id to pass to [`Photos::album`](super::Photos::album).
    pub id: AlbumId,
    /// `None` if it could not be read.
    pub name: Option<String>,
    /// It was deleted. Its photos stay in their libraries.
    pub is_deleted: bool,
}

/// A photo, with the data of its asset and its master.
///
/// If Apple has only the asset, `filename`, `original`, `raw` and `live_video` are `None`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Photo {
    /// The ids of the two records.
    pub id: PhotoId,
    /// See [`Master::filename`].
    pub filename: Option<String>,
    /// When the photo was taken.
    pub captured_at: Option<Timestamp>,
    /// When it was added to the library.
    pub added_at: Option<Timestamp>,
    /// The caption. In a Shared Library, others can change it.
    pub caption: Option<String>,
    /// Where the photo was taken. Also `None` if Apple's value cannot be read.
    pub location: Option<Location>,
    /// In a Shared Library, everyone shares the same favorites.
    pub is_favorite: bool,
    /// It is in the Hidden album.
    pub is_hidden: bool,
    /// It has edits.
    pub is_edited: bool,
    /// The picture or video as uploaded.
    pub original: Option<FileInfo>,
    /// The attached RAW.
    pub raw: Option<FileInfo>,
    /// The video of a Live Photo.
    pub live_video: Option<FileInfo>,
    /// The picture with the edits applied.
    pub edited: Option<FileInfo>,
    /// The video with the edits applied.
    pub edited_video: Option<FileInfo>,
}

impl Photo {
    /// Returns the details of one of its files, or `None` if it has no such file.
    pub fn file(&self, file: PhotoFile) -> Option<&FileInfo> {
        match file {
            PhotoFile::Original => self.original.as_ref(),
            PhotoFile::Raw => self.raw.as_ref(),
            PhotoFile::LiveVideo => self.live_video.as_ref(),
            PhotoFile::Edited => self.edited.as_ref(),
            PhotoFile::EditedVideo => self.edited_video.as_ref(),
        }
    }

    pub(super) fn from_halves(asset: Asset, master: Option<Master>) -> Self {
        let master =
            master.unwrap_or(Master { id: String::new(), filename: None, original: None, raw: None, live_video: None });
        Self {
            id: asset.id,
            filename: master.filename,
            captured_at: asset.captured_at,
            added_at: asset.added_at,
            caption: asset.caption,
            location: asset.location,
            is_favorite: asset.is_favorite,
            is_hidden: asset.is_hidden,
            is_edited: asset.is_edited,
            original: master.original,
            raw: master.raw,
            live_video: master.live_video,
            edited: asset.edited,
            edited_video: asset.edited_video,
        }
    }
}

/// The details of a file.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct FileInfo {
    /// The uniform type identifier, such as `public.heic`.
    pub type_id: Option<String>,
    /// In bytes.
    pub size: u64,
    /// `None` if Apple has none, or one in an unknown format. Downloads are then only checked by size.
    pub fingerprint: Option<Fingerprint>,
    /// Width and height in pixels.
    pub dimensions: Option<(u32, u32)>,
}

/// Extensions by type, except those of RAW files.
const EXTENSIONS: [(&str, &str); 10] = [
    ("public.jpeg", "jpg"),
    ("public.heic", "heic"),
    ("public.heif", "heif"),
    ("public.png", "png"),
    ("public.tiff", "tiff"),
    ("com.compuserve.gif", "gif"),
    ("org.webmproject.webp", "webp"),
    ("com.apple.quicktime-movie", "mov"),
    ("public.mpeg-4", "mp4"),
    ("com.apple.m4v-video", "m4v"),
];

impl FileInfo {
    /// The usual extension for this type, such as `dng`. `None` if the type is unknown.
    ///
    /// Apple stores a name only for the original, in [`Photo::filename`].
    pub fn extension(&self) -> Option<&'static str> {
        let type_id = self.type_id.as_deref()?;
        let known = EXTENSIONS.iter().find(|(known, _)| *known == type_id).map(|(_, extension)| *extension);
        known.or_else(|| raw_extension(type_id))
    }

    /// Reads the fields that begin with `prefix`. `None` without a valid size.
    pub(super) fn read(record: &Record, prefix: &str) -> Option<Self> {
        let name = |field: &str| format!("{prefix}{field}");
        let side = |field| record.field(&name(field)).as_u64().and_then(|n| u32::try_from(n).ok()).filter(|n| *n > 0);
        Some(Self {
            type_id: record.text(&name("FileType")).map(str::to_owned),
            size: record.field(&name("FileSize")).as_u64().filter(|size| *size > 0)?,
            fingerprint: record.text(&name("Fingerprint")).and_then(Fingerprint::parse),
            dimensions: side("Width").zip(side("Height")),
        })
    }
}

/// The files a photo can have.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PhotoFile {
    /// The picture or video as uploaded.
    Original,
    /// The attached RAW.
    Raw,
    /// The video of a Live Photo.
    LiveVideo,
    /// The picture with the edits applied.
    Edited,
    /// The video with the edits applied.
    EditedVideo,
}

impl PhotoFile {
    /// The prefix of its fields.
    pub(super) fn prefix(self) -> &'static str {
        match self {
            Self::Original => "resOriginal",
            Self::Raw => "resOriginalAlt",
            Self::LiveVideo => "resOriginalVidCompl",
            Self::Edited => "resJPEGFull",
            Self::EditedVideo => "resVidFull",
        }
    }

    /// Edits are on the asset, all other files on the master.
    pub(super) fn record_name(self, id: &PhotoId) -> &str {
        match self {
            Self::Original | Self::Raw | Self::LiveVideo => &id.master_id,
            Self::Edited | Self::EditedVideo => &id.asset_id,
        }
    }
}

/// Whether a record is still in this library: neither deleted permanently nor moved.
pub(super) fn is_here(record: &Record) -> bool {
    !record.is_deleted() && !record.flag(IS_SPARSE) && !record.flag(IS_EXPUNGED)
}

/// Reads a changed record of a library of this kind. `None` if it is of no type that is reported.
pub(super) fn read_change(record: &Record, library: LibraryKind) -> Option<Change> {
    let record_id = record.name().to_owned();
    // Only the personal library has albums.
    if library == LibraryKind::Personal {
        // When a photo is removed from an album, Apple returns only the name of the record.
        if record.record_type().is_none()
            && record.is_deleted()
            && let Some((asset_id, album_id)) = record_id.rsplit_once("-IN-").filter(|(asset, _)| is_safe_id(asset))
        {
            return Some(Change::RemovedFromAlbum { album_id: AlbumId::new(album_id), asset_id: asset_id.to_owned() });
        }
        match record.record_type() {
            Some(ALBUM) => return read_album(record),
            Some(IN_ALBUM) => return Some(read_place(record).unwrap_or(Change::Unreadable { record_id })),
            _ => {}
        }
    }
    if !record_id.is_empty() && !is_here(record) {
        return Some(Change::Removed { record_id });
    }
    let change = match record.record_type() {
        Some(ASSET) => read_asset(record).map(Change::Asset),
        Some(MASTER) if !record_id.is_empty() => Some(Change::Master(read_master(record))),
        Some(MASTER) | None => None,
        Some(_) => return None,
    };
    Some(change.unwrap_or(Change::Unreadable { record_id }))
}

/// Returns `None` for a folder.
fn read_album(record: &Record) -> Option<Change> {
    if record.field("albumType") == FOLDER || is_root_folder(record) {
        return None;
    }
    let is_deleted = record.is_deleted() || !is_there(record);
    Some(Change::Album(AlbumInfo { id: AlbumId::new(record.name()), name: read_text(record, NAME), is_deleted }))
}

/// Reads the record that puts a photo into an album.
fn read_place(record: &Record) -> Option<Change> {
    let asset_id = record.text("itemId").filter(|id| is_safe_id(id))?.to_owned();
    let album_id = AlbumId::new(record.text("containerId")?);
    Some(if record.is_deleted() || !is_there(record) {
        Change::RemovedFromAlbum { album_id, asset_id }
    } else {
        Change::AddedToAlbum { album_id, asset_id }
    })
}

/// Returns `None` if the id of the asset is not a safe file name, or the master is missing.
pub(super) fn read_asset(record: &Record) -> Option<Asset> {
    let asset_id = Some(record.name()).filter(|id| is_safe_id(id))?;
    let master_id = record.field("masterRef")["recordName"].as_str().filter(|name| !name.is_empty())?;
    let is_set = |field: &str| !record.field(field).is_null();
    Some(Asset {
        id: PhotoId::new(asset_id, master_id),
        captured_at: read_time(record.field(CAPTURED_AT)),
        added_at: read_time(record.field("addedDate")),
        caption: read_text(record, CAPTION),
        location: read_location(record),
        is_favorite: record.flag(IS_FAVORITE),
        is_hidden: record.flag("isHidden"),
        is_deleted: record.flag(IS_DELETED),
        is_edited: ["adjustmentType", "resJPEGFullFingerprint", "resVidFullFingerprint"].into_iter().any(is_set),
        edited: FileInfo::read(record, PhotoFile::Edited.prefix()),
        edited_video: FileInfo::read(record, PhotoFile::EditedVideo.prefix()),
    })
}

pub(super) fn read_master(record: &Record) -> Master {
    Master {
        id: record.name().to_owned(),
        filename: read_filename(record),
        original: FileInfo::read(record, PhotoFile::Original.prefix()),
        raw: FileInfo::read(record, PhotoFile::Raw.prefix()),
        live_video: FileInfo::read(record, PhotoFile::LiveVideo.prefix()),
    }
}

/// Milliseconds since 1970.
pub(super) fn read_time(value: &Value) -> Option<Timestamp> {
    Timestamp::from_millisecond(value.as_i64()?).ok()
}

/// Text that people wrote is Base64, or plain text if its type is `STRING`. `None` if it is empty.
pub(super) fn read_text(record: &Record, field: &str) -> Option<String> {
    let text = record.text(field)?;
    if record.field_type(field) == Some("STRING") {
        return Some(text.to_owned());
    }
    String::from_utf8(BASE64.decode(text).ok()?).ok()
}

/// The value of a field with text or other bytes, except for file names.
pub(super) fn encrypted(bytes: impl AsRef<[u8]>) -> Value {
    json!({ "value": BASE64.encode(bytes), "type": "ENCRYPTED_BYTES" })
}

fn read_filename(record: &Record) -> Option<String> {
    safe_name(&read_text(record, "filenameEnc")?)
}

/// Whether an id can be used as a file name.
fn is_safe_id(id: &str) -> bool {
    safe_name(id).as_deref() == Some(id)
}

/// The maximum length of a file name in bytes. Most file systems allow 255, which leaves room for a prefix.
const MAX_NAME: usize = 200;

/// Makes a file name safe to join to a path, on every system including Windows. `None` if nothing is left of it.
fn safe_name(name: &str) -> Option<String> {
    // Bidirectional control characters can disguise the extension.
    let turns =
        |c: char| matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    let name: String = name.chars().filter(|c| !c.is_control() && !turns(*c)).collect();
    let name = name.rsplit(['/', '\\']).next()?;
    let name: String = name.chars().map(|c| if "<>:\"|?*".contains(c) { '_' } else { c }).collect();
    // One less, for the `_` that may be added.
    let name = shortened(&name, MAX_NAME - 1);
    // Windows drops these at the end of a name.
    let name = name.trim_end_matches(['.', ' ']);
    if name.is_empty() {
        return None;
    }
    // A leading dot would hide the file, or make it a configuration file.
    Some(match name.strip_prefix('.') {
        Some(rest) => format!("_{rest}"),
        None if is_device(name) => format!("_{name}"),
        None => name.to_owned(),
    })
}

/// Shortens a name, but keeps its extension.
fn shortened(name: &str, length: usize) -> String {
    if name.len() <= length {
        return name.to_owned();
    }
    let ending = name.rfind('.').map_or("", |dot| &name[dot..]);
    let ending = if ending.len() <= 20 { ending } else { "" };
    let end = name.floor_char_boundary(length - ending.len());
    format!("{}{ending}", &name[..end])
}

/// Names that Windows reserves for devices, with any extension.
fn is_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let is_port = |port: &str| {
        let number = stem.strip_prefix(port).unwrap_or("");
        number.chars().count() == 1 && number.contains(|c: char| matches!(c, '0'..='9' | '¹' | '²' | '³'))
    };
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") || is_port("COM") || is_port("LPT")
}

/// Whether a name is a single path component.
pub(super) fn is_bare_name(name: &str) -> bool {
    !matches!(name, "" | "." | "..") && !name.contains(|c: char| matches!(c, '/' | '\\') || c.is_control())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(record: Value) -> Option<Change> {
        read_change(&Record::from_json(record), LibraryKind::Personal)
    }

    fn asset(name: &str, fields: Value) -> Value {
        let mut record = json!({ "recordName": name, "recordType": ASSET, "fields": fields });
        record["fields"]["masterRef"] = json!({ "value": { "recordName": "M/+=" } });
        record
    }

    fn filename(field: Value) -> Option<String> {
        let record = json!({ "recordName": "M", "recordType": MASTER, "fields": { "filenameEnc": field } });
        match read(record) {
            Some(Change::Master(master)) => master.filename,
            other => panic!("not a master: {other:?}"),
        }
    }

    #[test]
    fn an_asset() {
        let fields = json!({
            "assetDate": { "value": 1_780_000_000_000_i64 }, "addedDate": { "value": 1_780_000_001_000_i64 },
            "isFavorite": { "value": 1 }, "isHidden": { "value": 0 }, "adjustmentType": { "value": "com.apple.photo" },
            "resJPEGFullFileType": { "value": "public.jpeg" }, "resJPEGFullFileSize": { "value": 7 },
            "resJPEGFullFingerprint": { "value": "ATwOhIuR4KocWP8VlaBwfkRjd1Fz" },
            "resJPEGFullWidth": { "value": 30 }, "resJPEGFullHeight": { "value": 20 },
        });
        let Some(Change::Asset(asset)) = read(asset("A", fields)) else { panic!("an asset") };
        assert_eq!(asset.id, PhotoId::new("A", "M/+="));
        assert_eq!(asset.captured_at.unwrap().to_string(), "2026-05-28T20:26:40Z");
        assert!(asset.added_at > asset.captured_at);
        assert!(asset.is_favorite && asset.is_edited && !asset.is_hidden && !asset.is_deleted);
        let edited = FileInfo {
            type_id: Some("public.jpeg".into()),
            size: 7,
            fingerprint: Some(Fingerprint::of(b"a photo")),
            dimensions: Some((30, 20)),
        };
        assert_eq!((asset.edited, asset.edited_video), (Some(edited), None));
    }

    /// A photo without a date must be in the changes.
    #[test]
    fn a_photo_without_a_date_is_there() {
        for date in [json!(null), json!("yesterday"), json!(i64::MAX)] {
            let Some(Change::Asset(asset)) = read(asset("A", json!({ "assetDate": { "value": date } }))) else {
                panic!("an asset")
            };
            assert_eq!(asset.captured_at, None);
        }
    }

    #[test]
    fn a_caption() {
        let caption = |field: Value| match read(asset("A", json!({ CAPTION: field }))) {
            Some(Change::Asset(asset)) => asset.caption,
            other => panic!("not an asset: {other:?}"),
        };
        let text = "Käfer\non a leaf 🐞";
        assert_eq!(caption(json!({ "value": BASE64.encode(text), "type": "ENCRYPTED_BYTES" })).as_deref(), Some(text));
        assert_eq!(caption(json!({ "value": "", "type": "ENCRYPTED_BYTES" })), None);
        assert_eq!(caption(json!({ "value": BASE64.encode([0xff]) })), None);
        assert_eq!(caption(json!(null)), None);
    }

    /// Apple also sends file names as plain text.
    #[test]
    fn file_names_come_in_two_ways() {
        let encoded = BASE64.encode("IMG_0001.JPG");
        assert_eq!(filename(json!({ "value": encoded, "type": "ENCRYPTED_BYTES" })).as_deref(), Some("IMG_0001.JPG"));
        assert_eq!(filename(json!({ "value": encoded })).as_deref(), Some("IMG_0001.JPG"));
        assert_eq!(filename(json!({ "value": "IMG_0001.JPG", "type": "STRING" })).as_deref(), Some("IMG_0001.JPG"));
        assert_eq!(filename(json!({ "value": "not Base64!" })), None);
        assert_eq!(filename(json!({ "value": BASE64.encode([0xff, 0xfe]) })), None);
        assert_eq!(filename(json!(null)), None);
    }

    #[test]
    fn a_file_name_leads_nowhere_else() {
        for (name, expected) in [
            ("../../etc/passwd", Some("passwd")),
            ("/etc/passwd", Some("passwd")),
            ("C:\\Windows\\x.jpg", Some("x.jpg")),
            ("C:evil.dll", Some("C_evil.dll")),
            ("photo.jpg:stream", Some("photo.jpg_stream")),
            ("evil.exe. .", Some("evil.exe")),
            ("CON", Some("_CON")),
            ("nul.jpg", Some("_nul.jpg")),
            ("COM1 .jpg", Some("_COM1 .jpg")),
            ("lpt³", Some("_lpt³")),
            ("COMMON.JPG", Some("COMMON.JPG")),
            ("COM10.JPG", Some("COM10.JPG")),
            ("a\u{202e}gpj.exe", Some("agpj.exe")),
            (" . ", None),
            ("a/..", None),
            ("..", None),
            (".", None),
            (".\0.", None),
            ("a/", None),
            ("\n", None),
            ("a\nb\0.jpg", Some("ab.jpg")),
            (".hidden", Some("_hidden")),
            ("a/..jpg", Some("_.jpg")),
            ("Käfer 1.HEIC", Some("Käfer 1.HEIC")),
        ] {
            assert_eq!(filename(json!({ "value": name, "type": "STRING" })).as_deref(), expected, "{name:?}");
        }
    }

    #[test]
    fn a_long_file_name_keeps_its_ending() {
        let name = |name: String| filename(json!({ "value": name, "type": "STRING" })).unwrap();
        assert_eq!(name(format!("{}.HEIC", "a".repeat(195))).len(), 199);
        let long = name(format!("{}.HEIC", "ü".repeat(500)));
        assert!(long.len() >= 198 && long.len() <= 199 && long.ends_with("ü.HEIC"), "{long}");
        assert_eq!(name(format!("a.{}", "b".repeat(500))).len(), 199);
        // The added `_` must not make it longer than the maximum.
        assert_eq!(name(format!("CON.{}", "a".repeat(300))).len(), 200);
    }

    #[test]
    fn an_asset_id_leads_nowhere_else() {
        for name in ["../x", "a/b", "a\\b", "..", ".", "a\0", "", "C:x", "NUL", "a.", &"a".repeat(201)] {
            let unreadable = Change::Unreadable { record_id: name.into() };
            assert_eq!(read(asset(name, json!({}))), Some(unreadable), "{name:?}");
        }
    }

    #[test]
    fn what_is_gone_and_what_makes_no_sense() {
        let removed = Some(Change::Removed { record_id: "A".into() });
        assert_eq!(read(json!({ "recordName": "A", "deleted": true })), removed);
        for field in [IS_SPARSE, IS_EXPUNGED] {
            let fields = json!({ field: { "value": 1 } });
            assert_eq!(read(json!({ "recordName": "A", "recordType": ASSET, "fields": fields })), removed);
        }
        let unreadable = |id: &str| Some(Change::Unreadable { record_id: id.into() });
        assert_eq!(read(json!({ "recordName": "A", "recordType": ASSET, "fields": {} })), unreadable("A"));
        assert_eq!(read(json!({ "recordName": "A" })), unreadable("A"));
        assert_eq!(read(json!({ "recordType": MASTER })), unreadable(""));
        assert_eq!(read(json!(null)), unreadable(""));
        assert_eq!(read(json!({ "recordName": "A", "recordType": "CPLFace" })), None);
    }

    #[test]
    fn albums() {
        let album = |name: &str, fields: Value| match read(
            json!({ "recordName": name, "recordType": ALBUM, "fields": fields }),
        ) {
            Some(Change::Album(album)) => Some((album.name, album.is_deleted)),
            None => None,
            other => panic!("not an album: {other:?}"),
        };
        let name = encrypted("Käfer");
        assert_eq!(album("B", json!({ NAME: name, "albumType": { "value": 0 } })), Some((Some("Käfer".into()), false)));
        assert_eq!(album("B", json!({})), Some((None, false)));
        for field in [IS_DELETED, IS_EXPUNGED] {
            assert_eq!(album("B", json!({ field: { "value": 1 } })), Some((None, true)), "{field}");
        }
        assert_eq!(album("B", json!({ NAME: name, "albumType": { "value": 3 } })), None, "a folder");
        assert_eq!(album("----Root-Folder----", json!({})), None);
    }

    #[test]
    fn photos_in_albums() {
        let place = |asset: &str, more: Value| {
            let mut fields = json!({ "itemId": { "value": asset }, "containerId": { "value": "B" } });
            fields.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            read(json!({ "recordName": format!("{asset}-IN-B"), "recordType": IN_ALBUM, "fields": fields }))
        };
        let (album_id, asset_id) = (AlbumId::new("B"), "A".to_owned());
        let removed = Some(Change::RemovedFromAlbum { album_id: album_id.clone(), asset_id: asset_id.clone() });
        assert_eq!(place("A", json!({})), Some(Change::AddedToAlbum { album_id, asset_id }));
        for field in [IS_DELETED, IS_EXPUNGED] {
            assert_eq!(place("A", json!({ field: { "value": 1 } })), removed, "{field}");
        }
        let gone = json!({ "recordName": "A-IN-B", "deleted": true });
        assert_eq!(read(gone.clone()), removed);
        let in_shared = read_change(&Record::from_json(gone), LibraryKind::Shared);
        assert_eq!(in_shared, Some(Change::Removed { record_id: "A-IN-B".into() }), "it has no albums");

        let unreadable = |id: &str| Some(Change::Unreadable { record_id: id.into() });
        assert_eq!(place("../x", json!({})), unreadable("../x-IN-B"));
        assert_eq!(read(json!({ "recordName": "A-IN-B", "recordType": IN_ALBUM })), unreadable("A-IN-B"));
    }

    #[test]
    fn files() {
        let read = |fields: Value| FileInfo::read(&Record::from_json(json!({ "fields": fields })), "res");
        assert_eq!(read(json!({ "resFileType": { "value": "public.heic" } })), None);
        assert_eq!(read(json!({ "resFileSize": { "value": 0 } })), None);
        assert_eq!(read(json!({ "resFileSize": { "value": -5 } })), None);
        let bare = FileInfo { type_id: None, size: 5, fingerprint: None, dimensions: None };
        let odd =
            json!({ "resFileSize": { "value": 5 }, "resWidth": { "value": 9 }, "resFingerprint": { "value": "?" } });
        assert_eq!(read(odd), Some(bare));
    }
}
