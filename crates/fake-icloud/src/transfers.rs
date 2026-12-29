//! Uploads, downloads, and photos created from uploaded files.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{Path, Query, State as Extract};
use axum::http::header::{CONTENT_LENGTH, CONTENT_TYPE};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::stream;
use serde_json::{Value, json};

use crate::http::{Refusal, comes_from, cookies, demand, header, is_from_the_account, json_of, list, text};
use crate::library::{ending, fingerprint};
use crate::records::Turn;
use crate::server::Server;
use crate::state::{DownloadFault, PERSONAL, SHARED, State, Upload, UploadFault, master_of};

/// The field for an attached RAW.
pub(crate) const RAW_FIELD: &str = "resOriginalAltRes";
/// The file extensions that icloud.com uploads. Apple doesn't create photos from others, including RAW files.
const TAKEN: [&str; 9] = ["jpg", "jpeg", "hif", "heif", "heic", "png", "webp", "mov", "mp4"];

type Answer = Result<Response, Refusal>;
type Asked = Query<BTreeMap<String, String>>;

/// An upload URL for one file.
#[derive(Clone, Debug)]
pub(crate) struct Slot {
    /// The size the client announced, where required.
    size: Option<usize>,
    /// The library and record the file belongs to. None for a new photo.
    record: Option<(String, String)>,
}

/// An uploaded file.
#[derive(Clone, Debug)]
pub(crate) struct Receipt {
    /// The receipt, which the client must return unchanged.
    answer: Value,
    /// The key of its content.
    pub(crate) file: String,
    pub(crate) size: usize,
    pub(crate) fingerprint: String,
    pub(crate) record: Option<(String, String)>,
    /// The receipt deliberately doesn't match the file.
    wrong: bool,
}

/// The creation of one photo from an uploaded file.
#[derive(Clone, Debug)]
pub(crate) struct Job {
    /// How many status requests were answered with "still processing".
    asked: u32,
    error: Option<i64>,
    /// Set until the photo is done, and permanently after an error.
    photo: Option<Unfinished>,
}

/// A photo that is still being processed. The client already knows its id.
#[derive(Clone, Debug)]
struct Unfinished {
    asset: String,
    master: String,
    filename: String,
    taken_ms: i64,
    /// The key of its content.
    file: String,
    fingerprint: String,
}

impl State {
    /// Creates an upload URL.
    pub(crate) fn slot(&mut self, size: Option<usize>, record: Option<(String, String)>) -> String {
        let key = format!("u{}", self.next());
        self.slots.insert(key.clone(), Slot { size, record });
        format!("{}/bytes/{key}", self.root)
    }

    /// Adds photos to the library when their processing is done.
    pub(crate) fn finish_photos(&mut self) {
        let steps = self.switches.processing_steps;
        let done = self.jobs.values_mut().filter(|job| job.asked >= steps && job.error.is_none());
        let done: Vec<_> = done.filter_map(|job| job.photo.take()).collect();
        for photo in done {
            self.finish(&photo).expect("there is a personal library");
        }
    }

    fn finish(&mut self, photo: &Unfinished) -> Result<(), String> {
        if self.library(PERSONAL)?.get(&photo.master).is_none() {
            let bytes = self.files.get(&photo.file).cloned().unwrap_or_default();
            self.put_master(PERSONAL, &photo.master, &photo.filename, bytes)?;
        }
        self.put_asset(PERSONAL, &photo.asset, &photo.master, photo.taken_ms)
    }

    /// Photos that are still being processed and will succeed.
    fn unfinished(&self) -> impl Iterator<Item = &Unfinished> {
        self.jobs.values().filter(|job| job.error.is_none()).filter_map(|job| job.photo.as_ref())
    }

    /// Finds the file of a receipt.
    pub(crate) fn receipt(&self, given: &Value) -> Result<Receipt, Refusal> {
        let found = self.receipts.iter().find(|receipt| receipt.answer == *given);
        let found = found.ok_or_else(|| Refusal::Complaint(format!("unknown receipt: {given}")))?;
        demand!(!found.wrong, "the client used a receipt that doesn't match its file");
        Ok(found.clone())
    }
}

/// Counts concurrent uploads.
struct OnItsWay(Arc<Server>);

impl OnItsWay {
    fn new(server: &Arc<Server>) -> Self {
        let mut state = server.state();
        state.uploads_now += 1;
        state.most_uploads = state.most_uploads.max(state.uploads_now);
        Self(Arc::clone(server))
    }
}

impl Drop for OnItsWay {
    fn drop(&mut self) {
        let mut state = self.0.state();
        state.uploads_now = state.uploads_now.saturating_sub(1);
    }
}

pub(crate) async fn receive(
    Extract(server): Extract<Arc<Server>>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Answer {
    let (slot, fault, takes) = {
        let state = server.state();
        comes_from(&headers, &state.home)?;
        let slot = state.slots.get(&key).cloned();
        let slot = slot.ok_or_else(|| Refusal::Complaint(format!("unknown upload URL: {key}")))?;
        (slot, state.switches.upload_fault, state.switches.upload_ms)
    };
    let length = header(&headers, CONTENT_LENGTH.as_str()).and_then(|length| length.parse::<usize>().ok());
    let length = length.ok_or_else(|| Refusal::Complaint("a file without Content-Length".into()))?;
    if let Some(size) = slot.size {
        demand!(size == length, "the file has {length} bytes, but {size} were announced");
    }
    let _on_its_way = OnItsWay::new(&server);
    if fault == Some(UploadFault::Stalls) {
        server.never_answer().await;
    }
    let Ok(bytes) = to_bytes(body, usize::MAX).await else {
        // The client disconnected.
        return Err(Refusal::Answer(400, json!({ "reason": "the file ended early" })));
    };
    tokio::time::sleep(Duration::from_millis(takes)).await;

    let mut state = server.state();
    let (size, print) = (bytes.len(), fingerprint(&bytes));
    let said_size = if fault == Some(UploadFault::WrongSize) { size.saturating_sub(1) } else { size };
    let said_print = if fault == Some(UploadFault::WrongFingerprint) { fingerprint(b"another") } else { print.clone() };
    let file = format!("f{}", state.next());
    let mut answer = json!({
        "receipt": format!("receipt-{file}"), "size": said_size, "fileChecksum": said_print,
        "wrappingKey": "d3JhcHBpbmcga2V5", "referenceChecksum": "cmVmZXJlbmNl",
    });
    match fault {
        Some(UploadFault::Bare) => {
            answer.as_object_mut().expect("it is an object").retain(|key, _| key == "receipt");
        }
        // Base64 of the byte 2 followed by twenty zeros.
        Some(UploadFault::UnknownFingerprint) => answer["fileChecksum"] = json!("AgAAAAAAAAAAAAAAAAAAAAAAAAAA"),
        _ => {}
    }
    state.files.insert(file.clone(), bytes);
    let wrong = (said_size, &said_print) != (size, &print);
    let receipt = Receipt { answer: answer.clone(), file, size, fingerprint: print, record: slot.record, wrong };
    state.receipts.push(receipt);
    Ok(Json(json!({ "singleFile": answer })).into_response())
}

/// Aborts the response halfway.
fn broken() -> std::io::Error {
    std::io::Error::other("connection broken by the test")
}

/// The URL alone grants access. Clients must not send cookies.
pub(crate) async fn give(
    Extract(server): Extract<Arc<Server>>,
    Path(key): Path<String>,
    Query(query): Asked,
    headers: HeaderMap,
) -> Answer {
    demand!(cookies(&headers).is_empty(), "a cookie was sent with a download");
    let name = query.get("name").map(String::as_str).unwrap_or_default();
    demand!(!name.is_empty() && !name.contains("${f}"), "the placeholder for the file name was not replaced: {name}");
    let (bytes, fault) = {
        let state = server.state();
        (state.files.get(&key).cloned(), state.switches.download_fault)
    };
    let Some(bytes) = bytes else { return Ok(StatusCode::NOT_FOUND.into_response()) };

    let half = bytes.slice(..bytes.len() / 2);
    let length = bytes.len();
    let kind = [(CONTENT_TYPE, "application/octet-stream")];
    let whole = |body: Body| (kind.clone(), [(CONTENT_LENGTH, length)], body).into_response();
    Ok(match fault {
        None => (kind, bytes).into_response(),
        Some(DownloadFault::Short) => (kind, bytes.slice(..length.saturating_sub(1))).into_response(),
        Some(DownloadFault::OtherBytes) => {
            let mut other = bytes.to_vec();
            if let Some(last) = other.last_mut() {
                *last ^= 1;
            }
            (kind, other).into_response()
        }
        Some(DownloadFault::EndsEarly) => {
            let parts = stream::unfold(Some(half), |half| async {
                match half {
                    Some(half) => Some((Ok(half), None)),
                    None => {
                        // Give the first half time to be sent.
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        Some((Err(broken()), None))
                    }
                }
            });
            whole(Body::from_stream(parts))
        }
        Some(DownloadFault::Stalls) => {
            let parts = stream::unfold((Some(half), server), |(half, server)| async {
                if let Some(half) = half {
                    return Some((Ok(half), (None, server)));
                }
                server.stopped().await;
                Some((Err(broken()), (None, server)))
            });
            whole(Body::from_stream(parts))
        }
        Some(DownloadFault::Slow(pause)) => {
            let part = length.div_ceil(10).max(1);
            let parts = stream::unfold(bytes, move |mut bytes| async move {
                if bytes.is_empty() {
                    return None;
                }
                tokio::time::sleep(Duration::from_millis(pause)).await;
                let next = bytes.split_to(part.min(bytes.len()));
                Some((Ok::<_, std::io::Error>(next), bytes))
            });
            whole(Body::from_stream(parts))
        }
    })
}

/// icloud.com uploads to the personal library only.
fn is_personal(body: &Value) -> Result<(), Refusal> {
    demand!(body["zoneName"] == PERSONAL, "zoneName is {}, but new photos go to {PERSONAL}", body["zoneName"]);
    Ok(())
}

pub(crate) async fn create_url(
    Extract(server): Extract<Arc<Server>>,
    Query(query): Asked,
    headers: HeaderMap,
    body: Bytes,
) -> Answer {
    let mut state = server.state();
    is_from_the_account(&state, &headers, &query)?;
    let body = json_of(&body)?;
    is_personal(&body)?;
    let files = body["assets"].as_object().filter(|files| !files.is_empty());
    let files = files.ok_or_else(|| Refusal::Complaint("no assets to make addresses for".into()))?;
    if state.switches.storage_full {
        return Err(Refusal::Answer(400, json!({ "reason": "QUOTA_EXCEEDED" })));
    }
    let mut urls = serde_json::Map::new();
    for (key, size) in files {
        let size = size.as_u64().and_then(|size| usize::try_from(size).ok());
        let size = size.ok_or_else(|| Refusal::Complaint(format!("the size of {key} is {}", files[key])))?;
        urls.insert(key.clone(), json!(state.slot(Some(size), None)));
    }
    Ok(Json(json!({ "uploadUrls": urls })).into_response())
}

/// Creates photos from uploaded files.
pub(crate) async fn put_asset(
    Extract(server): Extract<Arc<Server>>,
    Query(query): Asked,
    headers: HeaderMap,
    body: Bytes,
) -> Answer {
    let _turn = Turn::take(&server).await;
    let mut state = server.state();
    is_from_the_account(&state, &headers, &query)?;
    let body = json_of(&body)?;
    is_personal(&body)?;
    text(&body, "importGroup")?;
    let time_zone = text(&body, "localTimeZoneId")?;
    let mut answers = Vec::new();
    for file in list(&body, "files")? {
        let filename = text(file, "fileName")?;
        demand!(!filename.contains(['/', '\\']), "the file name contains a path: {filename}");
        let number = |name: &str| {
            file[name].as_i64().ok_or_else(|| Refusal::Complaint(format!("{name} is not an integer: {}", file[name])))
        };
        let offset = number("timeZoneOffset")?;
        demand!(offset.abs() <= 14 * 60, "timeZoneOffset is {offset}, expected minutes");
        let modified_ms = number("lastModDate")?;
        let receipt = state.receipt(&file["singleFileUploadRequest"])?;
        demand!(receipt.record.is_none(), "a new photo from a file that was uploaded for {:?}", receipt.record);
        state.uploads.push(Upload {
            filename: filename.into(),
            time_zone: time_zone.into(),
            time_zone_offset: offset,
            modified_ms,
        });
        answers.push(make_photo(&mut state, filename, modified_ms, &receipt).map_err(Refusal::Complaint)?);
    }
    Ok(Json(answers).into_response())
}

fn make_photo(state: &mut State, filename: &str, taken_ms: i64, receipt: &Receipt) -> Result<Value, String> {
    if !TAKEN.contains(&ending(filename).as_str()) {
        let why = json!({ "status": 415, "isRetryable": false, "errorMessage": "unsupported file type" });
        return Ok(json!({ "response": why }));
    }
    let mut known = state.library(PERSONAL)?.with_file(&receipt.fingerprint);
    if let Some(photo) = state.unfinished().find(|photo| photo.fingerprint == receipt.fingerprint) {
        known = Some((photo.asset.clone(), photo.master.clone(), true));
    }
    if let Some((asset, master, true)) = &known {
        let there = json!({ "status": 409, "isRetryable": false, "errorMessage": "duplicate photo found" });
        return Ok(json!({ "cplAsset": asset, "cplMaster": master, "response": there }));
    }
    let is_taken = |name: &str| {
        [PERSONAL, SHARED].iter().any(|l| state.record(l, name).is_some())
            || state.unfinished().any(|p| p.asset == name)
    };
    let mut asset = filename.to_owned();
    let mut number = 2;
    while is_taken(&asset) {
        asset = format!("{filename}-{number}");
        number += 1;
    }
    let master = known.map_or_else(|| master_of(&asset), |(_, master, _)| master);
    let photo = Unfinished {
        asset: asset.clone(),
        master: master.clone(),
        filename: filename.into(),
        taken_ms,
        file: receipt.file.clone(),
        fingerprint: receipt.fingerprint.clone(),
    };
    let job = format!("job-{}", state.next());
    state.jobs.insert(job.clone(), Job { asked: 0, error: state.switches.processing_error, photo: Some(photo) });
    Ok(json!({
        "uploadJobId": job, "cplAsset": asset, "cplMaster": master, "response": { "status": 200 },
    }))
}

pub(crate) async fn upload_status(
    Extract(server): Extract<Arc<Server>>,
    Query(query): Asked,
    headers: HeaderMap,
    body: Bytes,
) -> Answer {
    let mut state = server.state();
    is_from_the_account(&state, &headers, &query)?;
    let body = json_of(&body)?;
    let steps = state.switches.processing_steps;
    let mut answers = serde_json::Map::new();
    for name in list(&body, "uploadJobIds")? {
        let name = name.as_str().ok_or_else(|| Refusal::Complaint(format!("{name} is not a job id")))?;
        let answer = match state.jobs.get_mut(name) {
            Some(job) if job.asked < steps => {
                let percent = 100 * job.asked / steps;
                job.asked += 1;
                json!({ "progress": percent })
            }
            Some(Job { error: Some(code), .. }) => json!({ "errorCode": code }),
            Some(_) => json!({ "progress": 100 }),
            None => json!({ "errorCode": 404 }),
        };
        answers.insert(name.into(), answer);
    }
    Ok(Json(Value::Object(answers)).into_response())
}
