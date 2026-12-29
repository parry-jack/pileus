//! The state of the account, its switches, and what is recorded about the client.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::OPERATIONS;
use crate::library::{Library, PhotoFile, Record, SPARSE, fingerprint, int, string};
use crate::sign_in::SignIn;
use crate::transfers::{Job, Receipt, Slot};

/// The zone of the personal library.
pub const PERSONAL: &str = "PrimarySync";
/// The zone of the Shared Library.
pub const SHARED: &str = "SharedSync-1";
/// The record name of the account's owner. Private.
pub const OWNER: &str = "_0f8e7d6c5b4a39281706f5e4d3c2b1a0";
/// The record name of the other person who may own the Shared Library. Private.
pub const OTHER_OWNER: &str = "_a1b2c3d4e5f60718293a4b5c6d7e8f90";
/// The capture date of all photos: 2026-05-28, 20:26:40 UTC.
const TAKEN_MS: i64 = 1_780_000_000_000;
/// A zone unrelated to the libraries, which every account has.
const OTHER_ZONE: &str = "CMM-1";

/// Whether the account has a Shared Library, and who owns it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SharedLibrary {
    /// The account owns it: it is in the database `private`.
    #[default]
    Owned,
    /// Someone else owns it: it is in the database `shared`.
    Joined,
    /// There is no Shared Library.
    None,
}

/// A fault in every download.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadFault {
    /// The connection breaks halfway through the file.
    EndsEarly,
    /// The response is complete, but the file's last byte is missing.
    Short,
    /// The size is right, but one byte is wrong.
    OtherBytes,
    /// The transfer stops halfway without closing the connection.
    Stalls,
    /// Each tenth of the file is delayed by this many milliseconds.
    Slow(u64),
}

/// A fault in every upload.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UploadFault {
    /// The receipt states one byte less than arrived.
    WrongSize,
    /// The receipt has the fingerprint of another file.
    WrongFingerprint,
    /// The receipt has neither a size nor a fingerprint.
    Bare,
    /// The fingerprint in the receipt has an unknown type (first byte is not 1).
    UnknownFingerprint,
    /// Nothing is read or answered.
    Stalls,
}

/// What a test can set. Each switch stays set until changed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Switches {
    /// The account uses a security key ([`KEY_ID`](crate::KEY_ID)) instead of codes.
    pub security_key: bool,
    /// The first attempt of every sign-in is refused with -900007, as Apple does. On by default.
    pub first_try_refused: bool,
    /// The password is hashed once more as text (`s2k_fo`), as for some accounts.
    pub hex_password_hash: bool,
    /// A second factor is always required, even for a trusted client.
    pub always_second_factor: bool,
    /// The account's `dsid`.
    pub account_id: String,
    /// The account is locked, even for the correct password.
    pub account_locked: bool,
    /// Apple wants to show a notice: a correct password gets 412 until `repair/complete`.
    pub repair_wanted: bool,
    /// Requests for a new code on the devices are refused.
    pub codes_declined: bool,
    /// The status of the response to a correct code or key. Apple also uses 409 and 412, and marks a code as correct in
    /// the body.
    pub right_code_status: u16,
    /// The second factor's details come as a web page with the JSON in a script.
    pub factors_as_page: bool,
    /// The account belongs to another domain, such as `icloud.com.cn`.
    pub other_region: Option<String>,
    /// Session cookies expire, with a two-digit year.
    pub two_digit_years: bool,
    /// "Access iCloud Data on the Web" is on. On by default.
    pub web_access: bool,
    /// Advanced Data Protection is on.
    pub advanced_data_protection: bool,
    /// Services left out of `webservices`: `ckdatabasews`, `photosupload`, `sharedlibrary`.
    pub missing_services: BTreeSet<String>,
    /// Replacement URLs for services.
    pub service_addresses: BTreeMap<String, String>,

    /// Whether there is a Shared Library, and who owns it.
    pub shared_library: SharedLibrary,
    /// The account has no iCloud Photos, so neither library exists.
    pub no_libraries: bool,
    /// File names are plain text instead of Base64, for photos added from now on.
    pub plain_file_names: bool,
    /// Records per page of `changes/zone`. Five by default.
    pub page_size: usize,
    /// This many of the next `records/modify` requests are refused as conflicting with another change.
    pub busy_changes: u32,
    /// This many of the next `records/lookup` responses have change tags that are immediately out of date.
    pub stale_lookups: u32,
    /// Records that can't be changed or moved, each with its error code, such as `ACCESS_DENIED`.
    pub refused_records: BTreeMap<String, String>,
    /// The `batchError` in the response to every move, such as `{"serverErrorCode": "QUOTA_EXCEEDED"}`. Nothing is
    /// moved.
    pub move_refusal: Option<Value>,
    /// How long a change takes, in milliseconds. Concurrent changes are refused.
    pub change_ms: u64,

    /// The account's storage is full.
    pub storage_full: bool,
    /// How many times `uploadStatus` reports a photo as still processing. Until it is done, the photo is in no library.
    /// Setting 0 finishes all pending photos.
    pub processing_steps: u32,
    /// Processing of files uploaded from now on fails with this `errorCode`.
    pub processing_error: Option<i64>,
    /// The minimum duration of an upload, in milliseconds.
    pub upload_ms: u64,
    /// A fault in every upload.
    pub upload_fault: Option<UploadFault>,
    /// A fault in every download.
    pub download_fault: Option<DownloadFault>,
}

impl Default for Switches {
    fn default() -> Self {
        Self {
            security_key: false,
            first_try_refused: true,
            hex_password_hash: false,
            always_second_factor: false,
            account_id: "42".into(),
            account_locked: false,
            repair_wanted: false,
            codes_declined: false,
            right_code_status: 204,
            factors_as_page: false,
            other_region: None,
            two_digit_years: false,
            web_access: true,
            advanced_data_protection: false,
            missing_services: BTreeSet::new(),
            service_addresses: BTreeMap::new(),
            shared_library: SharedLibrary::Owned,
            no_libraries: false,
            plain_file_names: false,
            page_size: 5,
            busy_changes: 0,
            stale_lookups: 0,
            refused_records: BTreeMap::new(),
            move_refusal: None,
            change_ms: 10,
            storage_full: false,
            processing_steps: 0,
            processing_error: None,
            upload_ms: 30,
            upload_fault: None,
            download_fault: None,
        }
    }
}

/// What a client stated about an uploaded file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Upload {
    /// The name of the file.
    pub filename: String,
    /// The time zone's IANA name, such as `Asia/Kolkata`.
    pub time_zone: String,
    /// UTC minus local time in minutes, as in JavaScript: -330 for India.
    pub time_zone_offset: i64,
    /// The modification time, in milliseconds since 1970.
    pub modified_ms: i64,
}

/// A response planned by one of the `…_next` functions.
#[derive(Clone, Debug)]
pub(crate) enum Planned {
    Answer { status: u16, headers: Vec<(String, String)>, body: Value },
    Lose,
    Stall,
}

/// The switches, and what was recorded about the client.
pub struct State {
    /// What a test can set.
    pub switches: Switches,

    /// The client's invalid requests. See [`FakeICloud::assert_no_complaints`](crate::FakeICloud).
    pub complaints: Vec<String>,
    /// The requested operations in order. See [`crate::OPERATIONS`].
    pub requests: Vec<String>,
    /// How many sessions were created with `accountLogin`. For each, Apple sends the user an email.
    pub sessions: u32,
    /// How many times the client requested a new code on the devices.
    pub codes_requested: u32,
    /// The ids of the phones that were sent a code.
    pub texts_sent: Vec<i64>,
    /// How many changes were refused because another was in progress.
    pub clashes: u32,
    /// The highest number of concurrent uploads.
    pub most_uploads: usize,
    /// What the client stated about the uploaded files.
    pub uploads: Vec<Upload>,

    pub(crate) root: String,
    pub(crate) home: String,
    pub(crate) planned: BTreeMap<String, VecDeque<Planned>>,
    /// A counter for unique names.
    counter: u64,

    pub(crate) sign_ins: Vec<SignIn>,
    /// The session tokens, and whether they can start a session, which requires a completed second factor.
    pub(crate) tokens: BTreeMap<String, bool>,
    pub(crate) trust_tokens: BTreeSet<String>,
    /// The cookies of all sessions, and whether they are still valid.
    pub(crate) cookies: BTreeMap<String, bool>,

    pub(crate) libraries: BTreeMap<String, Library>,
    /// Increasing this invalidates all earlier sync tokens.
    pub(crate) token_generation: u32,
    pub(crate) changing: u32,

    /// File contents by the last segment of their URL.
    pub(crate) files: BTreeMap<String, Bytes>,
    pub(crate) slots: BTreeMap<String, Slot>,
    pub(crate) receipts: Vec<Receipt>,
    pub(crate) jobs: BTreeMap<String, Job>,
    pub(crate) uploads_now: usize,
}

impl fmt::Debug for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("State")
            .field("switches", &self.switches)
            .field("complaints", &self.complaints)
            .field("requests", &self.requests)
            .field("sessions", &self.sessions)
            .finish_non_exhaustive()
    }
}

pub(crate) fn now_ms() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
}

/// The default record name of an asset's master.
pub(crate) fn master_of(asset: &str) -> String {
    format!("m-{asset}")
}

impl State {
    pub(crate) fn new(root: String, home: String) -> Self {
        let libraries = [PERSONAL, SHARED, OTHER_ZONE].map(|name| (name.into(), Library::default()));
        let mut state = Self {
            switches: Switches::default(),
            complaints: Vec::new(),
            requests: Vec::new(),
            sessions: 0,
            codes_requested: 0,
            texts_sent: Vec::new(),
            clashes: 0,
            most_uploads: 0,
            uploads: Vec::new(),
            root,
            home,
            planned: BTreeMap::new(),
            counter: 0,
            sign_ins: Vec::new(),
            tokens: BTreeMap::new(),
            trust_tokens: BTreeSet::new(),
            cookies: BTreeMap::new(),
            libraries: libraries.into(),
            token_generation: 0,
            changing: 0,
            files: BTreeMap::new(),
            slots: BTreeMap::new(),
            receipts: Vec::new(),
            jobs: BTreeMap::new(),
            uploads_now: 0,
        };
        state.add_root_folders();
        state
    }

    pub(crate) fn complain(&mut self, operation: &str, words: &str) {
        let complaint = format!("{operation}: {words}");
        eprintln!("fake-icloud: {complaint}");
        self.complaints.push(complaint);
    }

    /// A unique number.
    pub(crate) fn next(&mut self) -> u64 {
        self.counter += 1;
        self.counter
    }

    pub(crate) fn was_session(&self, cookie: &str) -> bool {
        self.cookies.contains_key(cookie)
    }

    pub(crate) fn is_session(&self, cookie: &str) -> bool {
        self.cookies.get(cookie) == Some(&true)
    }

    pub(crate) fn end_sessions(&mut self) {
        self.cookies.values_mut().for_each(|holds| *holds = false);
    }

    /// Ends all sessions and revokes the tokens that could start new ones.
    pub(crate) fn sign_out(&mut self) {
        self.end_sessions();
        self.tokens.clear();
    }

    /// Plans the next responses for an operation.
    pub(crate) fn plan(&mut self, operation: &str, times: u32, planned: Planned) -> Result<(), String> {
        if !OPERATIONS.contains(&operation) || operation == "control" {
            return Err(format!("there is no operation {operation}, only {OPERATIONS:?}"));
        }
        let queue = self.planned.entry(operation.into()).or_default();
        queue.extend((0..times).map(|_| planned.clone()));
        Ok(())
    }

    /// The complete zone ids in a database, unordered.
    pub(crate) fn zones(&self, database: &str) -> Vec<Value> {
        let zone = |name: &str, owner: &str| json!({ "zoneName": name, "ownerRecordName": owner, "zoneType": "REGULAR_CUSTOM_ZONE" });
        let photos = !self.switches.no_libraries;
        match (database, self.switches.shared_library) {
            ("private", shared) => {
                let own = photos && shared == SharedLibrary::Owned;
                let mut zones: Vec<_> = own.then(|| zone(SHARED, OWNER)).into_iter().collect();
                zones.push(zone(OTHER_ZONE, OWNER));
                zones.extend(photos.then(|| zone(PERSONAL, OWNER)));
                zones
            }
            ("shared", SharedLibrary::Joined) if photos => vec![zone(SHARED, OTHER_OWNER)],
            _ => Vec::new(),
        }
    }

    pub(crate) fn library(&self, name: &str) -> Result<&Library, String> {
        self.libraries.get(name).ok_or_else(|| format!("there is no library {name}, only {PERSONAL} and {SHARED}"))
    }

    fn library_mut(&mut self, name: &str) -> Result<&mut Library, String> {
        self.library(name)?;
        Ok(self.libraries.entry(name.into()).or_default())
    }

    /// Writes a record and gives it a new change tag.
    pub(crate) fn write(
        &mut self,
        library: &str,
        name: &str,
        kind: &str,
        fields: Map<String, Value>,
    ) -> Result<(), String> {
        let record = Record { kind: kind.into(), tag: format!("t{:x}", self.next()), modified: now_ms(), fields };
        self.library_mut(library)?.put(name, record);
        Ok(())
    }

    /// Changes fields of a record and gives it a new change tag. Null removes a field.
    pub(crate) fn change(&mut self, library: &str, name: &str, new: &Map<String, Value>) -> Result<(), String> {
        let record = self.library(library)?.get(name).ok_or_else(|| format!("{library} has no record {name}"))?;
        let (kind, mut fields) = (record.kind.clone(), record.fields.clone());
        for (field, value) in new {
            if value.is_null() {
                fields.remove(field);
            } else {
                fields.insert(field.clone(), value.clone());
            }
        }
        self.write(library, name, &kind, fields)
    }

    pub(crate) fn remove(&mut self, library: &str, name: &str) -> Result<(), String> {
        let gone = self.library_mut(library)?.remove(name);
        gone.map(|_| ()).ok_or_else(|| format!("{library} has no record {name}"))
    }

    /// Writes any record that has a name, a type and fields.
    pub(crate) fn put_record(&mut self, library: &str, record: &Value) -> Result<(), String> {
        let (Some(name), Some(kind)) = (record["recordName"].as_str(), record["recordType"].as_str()) else {
            return Err("a record needs a recordName and a recordType".into());
        };
        let fields = record["fields"].as_object().cloned().unwrap_or_default();
        self.write(library, name, kind, fields)
    }

    /// The fields that describe a file.
    pub(crate) fn file_fields(&mut self, name: &str, file: PhotoFile, bytes: Bytes) -> Map<String, Value> {
        let key = format!("f{}", self.next());
        let video = file.type_id(name) == "com.apple.quicktime-movie";
        let (width, height) = if video { (1920, 1080) } else { (6000, 4000) };
        let print = fingerprint(&bytes);
        let resource = self.resource(&key, &print, bytes.len());
        let size = i64::try_from(bytes.len()).unwrap_or(i64::MAX);
        self.files.insert(key, bytes);
        let fields = [
            ("FileType", string(file.type_id(name))),
            ("FileSize", int(size)),
            ("Fingerprint", string(&print)),
            ("Width", int(width)),
            ("Height", int(height)),
            ("Res", resource),
        ];
        fields.into_iter().map(|(field, value)| (format!("{}{field}", file.prefix()), value)).collect()
    }

    /// The value of a file's resource field. `${f}` in the URL is the client's to replace with a file name.
    pub(crate) fn resource(&self, key: &str, print: &str, size: usize) -> Value {
        let url = format!("{}/bytes/{key}?name=${{f}}", self.root);
        json!({ "value": { "fileChecksum": print, "size": size, "downloadURL": url }, "type": "ASSETID" })
    }

    pub(crate) fn file_name(&self, name: &str) -> Value {
        if self.switches.plain_file_names {
            return string(name);
        }
        json!({ "value": BASE64.encode(name), "type": "ENCRYPTED_BYTES" })
    }

    /// Creates both records of a photo.
    pub(crate) fn put_photo(
        &mut self,
        library: &str,
        asset: &str,
        name: &str,
        bytes: Bytes,
        taken_ms: i64,
    ) -> Result<(), String> {
        let master = master_of(asset);
        self.put_master(library, &master, name, bytes)?;
        self.put_asset(library, asset, &master, taken_ms)
    }

    /// Creates a master with the photo's file and file name.
    pub(crate) fn put_master(&mut self, library: &str, master: &str, name: &str, bytes: Bytes) -> Result<(), String> {
        self.library(library)?;
        let mut files = self.file_fields(name, PhotoFile::Original, bytes);
        files.insert("filenameEnc".into(), self.file_name(name));
        self.write(library, master, "CPLMaster", files)
    }

    /// Creates the asset for an existing master.
    pub(crate) fn put_asset(&mut self, library: &str, asset: &str, master: &str, taken_ms: i64) -> Result<(), String> {
        let seen = json!({
            "masterRef": { "value": { "recordName": master, "action": "DELETE_SELF" }, "type": "REFERENCE" },
            "assetDate": { "value": taken_ms, "type": "TIMESTAMP" },
            "addedDate": { "value": now_ms(), "type": "TIMESTAMP" },
            "isFavorite": int(0), "isHidden": int(0), "isDeleted": int(0),
        });
        self.write(library, asset, "CPLAsset", seen.as_object().cloned().unwrap_or_default())
    }

    /// The record that holds a file's fields.
    fn holder(&self, library: &str, asset: &str, file: PhotoFile) -> Result<String, String> {
        let found = self.library(library)?.get(asset).ok_or_else(|| format!("{library} has no photo {asset}"))?;
        if file.is_on_the_asset() {
            return Ok(asset.into());
        }
        found.master().map(Into::into).ok_or_else(|| format!("{asset} has no master"))
    }

    /// Adds a photo, or another file to an existing one.
    pub(crate) fn put(&mut self, library: &str, name: &str, file: PhotoFile, bytes: Bytes) -> Result<(), String> {
        if file == PhotoFile::Original {
            return self.put_photo(library, name, name, bytes, TAKEN_MS);
        }
        self.put_file(library, name, file, bytes)
    }

    fn put_file(&mut self, library: &str, asset: &str, file: PhotoFile, bytes: Bytes) -> Result<(), String> {
        let holder = self.holder(library, asset, file)?;
        let mut fields = self.file_fields(asset, file, bytes);
        if file.is_on_the_asset() {
            fields.insert("adjustmentType".into(), string("com.apple.photo"));
        }
        self.change(library, &holder, &fields)
    }

    /// The content of a file. None if the photo has no such file.
    pub(crate) fn file(&self, library: &str, asset: &str, file: PhotoFile) -> Option<Bytes> {
        let holder = self.holder(library, asset, file).ok()?;
        let record = self.library(library).ok()?.get(&holder)?;
        let url = record.fields.get(&format!("{}Res", file.prefix()))?["value"]["downloadURL"].as_str()?;
        let key = url.strip_prefix(&format!("{}/bytes/", self.root))?.split('?').next()?;
        self.files.get(key).cloned()
    }

    /// The visible photos in a library.
    pub(crate) fn photos(&self, library: &str) -> Result<Vec<String>, String> {
        let here = self.library(library)?.records().filter(|(_, record)| record.is_a_photo_here());
        Ok(here.map(|(name, _)| name.to_owned()).collect())
    }

    pub(crate) fn record(&self, library: &str, name: &str) -> Option<Value> {
        let database = if library == SHARED && self.switches.shared_library == SharedLibrary::Joined {
            "shared"
        } else {
            "private"
        };
        let zone = self.zones(database).into_iter().find(|zone| zone["zoneName"] == library).unwrap_or_default();
        Some(self.library(library).ok()?.get(name)?.to_json(name, &zone, &Value::Null))
    }

    /// Moves both records of a photo. In the personal library, a marker of the move remains.
    pub(crate) fn move_photo(&mut self, from: &str, to: &str, asset: &str) -> Result<(), String> {
        self.library(to)?;
        let here = self.library(from)?.get(asset).filter(|record| record.is_a_photo_here());
        let here = here.ok_or_else(|| format!("{from} has no photo {asset}"))?;
        for name in here.master().map(str::to_owned).into_iter().chain([asset.to_owned()]) {
            let Some(record) = self.library(from)?.get(&name).cloned() else { continue };
            self.write(to, &name, &record.kind, record.fields.clone())?;
            // Another photo can have the same master.
            let shares = |(other, r): (&str, &Record)| other != asset && r.master() == Some(&name) && !r.is_set(SPARSE);
            if self.library(from)?.records().any(shares) {
                continue;
            }
            if from == PERSONAL && name == asset {
                let left = Map::from_iter([(SPARSE.to_owned(), int(1))]);
                self.write(from, &name, &record.kind, left)?;
            } else {
                self.remove(from, &name)?;
            }
        }
        Ok(())
    }
}
