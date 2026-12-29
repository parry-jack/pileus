//! Uploads.
//!
//! icloud.com uploads a photo in four steps (`photosupload`): it asks for a URL, sends the file there, creates a photo
//! from the receipt, and asks for its status.

use std::fmt;
use std::io;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use bytes::Bytes;
use futures_core::Stream;
use jiff::ZonedDateTime;
use jiff::tz::TimeZone;
use serde_json::{Value, json};
use tokio::fs::File;
use tokio_util::io::ReaderStream;

use super::fingerprint::{Fingerprint, Fingerprinter};
use super::records::{PhotoId, is_bare_name};
use crate::client::{Client, Service};
use crate::error::{Error, ErrorKind, Result};
use crate::transport::Activity;

/// How much of a file is read at a time.
const READ_SIZE: usize = 256 * 1024;
/// The largest piece that is passed on at once. Each piece counts as progress for the timeout.
const PIECE_SIZE: usize = 64 * 1024;
const UPLOAD: &str = "upload a file";
const STATUS: &str = "check an upload";

/// The content of a file to upload.
///
/// Its size and fingerprint are calculated during the upload and compared with Apple's receipt.
///
/// ```
/// use pileus::photos::{FileBody, Fingerprint};
///
/// let bytes = b"the content of a file".to_vec();
/// let fingerprint = Fingerprint::of(&bytes);
/// let body = FileBody::from_bytes(bytes).expect_fingerprint(fingerprint);
/// ```
pub struct FileBody {
    size: u64,
    /// Never contended. It makes this type `Sync` for every stream.
    stream: Mutex<Pin<Box<dyn Stream<Item = io::Result<Bytes>> + Send>>>,
    expected: Option<Fingerprint>,
}

impl FileBody {
    /// From bytes in memory.
    pub fn from_bytes(bytes: impl Into<Bytes>) -> Self {
        let bytes = bytes.into();
        let size = bytes.len() as u64;
        Self::from_stream(size, futures_util::stream::iter([Ok(bytes)]))
    }

    /// From a local file, which is read during the upload. To report progress, use [`from_stream`](Self::from_stream)
    /// and count the bytes in the stream.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Io`] if it cannot be opened.
    pub async fn from_path(path: impl AsRef<Path>) -> Result<Self> {
        Ok(Self::open(path.as_ref()).await?.0)
    }

    /// From a stream of exactly `size` bytes. If the length differs, or the stream returns an error, the upload fails
    /// with [`ErrorKind::Io`].
    pub fn from_stream(size: u64, stream: impl Stream<Item = io::Result<Bytes>> + Send + 'static) -> Self {
        Self { size, stream: Mutex::new(Box::pin(stream)), expected: None }
    }

    /// Sets the fingerprint that the content must have. If it differs, the upload fails with
    /// [`ErrorKind::FingerprintMismatch`], and no photo is created or changed.
    #[must_use]
    pub fn expect_fingerprint(mut self, fingerprint: Fingerprint) -> Self {
        self.expected = Some(fingerprint);
        self
    }

    async fn open(path: &Path) -> Result<(Self, std::fs::Metadata)> {
        let opened = async {
            let file = File::open(path).await?;
            let metadata = file.metadata().await?;
            if metadata.is_dir() { Err(io::ErrorKind::IsADirectory.into()) } else { Ok((file, metadata)) }
        };
        let (file, metadata) = opened.await.map_err(|error| Error::io("open a file", error))?;
        Ok((Self::from_stream(metadata.len(), ReaderStream::with_capacity(file, READ_SIZE)), metadata))
    }

    pub(super) fn size(&self) -> u64 {
        self.size
    }

    pub(super) fn expected(&self) -> Option<Fingerprint> {
        self.expected
    }

    /// Fails for an empty file.
    pub(super) fn check(&self, operation: &'static str) -> Result<()> {
        if self.size == 0 { Err(Error::invalid(operation, "the file is empty")) } else { Ok(()) }
    }

    fn poll_stream(&mut self, cx: &mut Context<'_>) -> Poll<Option<io::Result<Bytes>>> {
        self.stream.get_mut().unwrap_or_else(PoisonError::into_inner).as_mut().poll_next(cx)
    }
}

impl fmt::Debug for FileBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FileBody").field("size", &self.size).field("expected", &self.expected).finish_non_exhaustive()
    }
}

/// A photo or video to upload.
///
/// ```no_run
/// # async fn example(library: &pileus::photos::Library) -> Result<(), Box<dyn std::error::Error>> {
/// use pileus::photos::{FileBody, Upload};
///
/// library.upload(Upload::from_path("IMG_0001.JPG").await?).await?;
///
/// let taken = "2026-07-01T12:00:00+05:30[Asia/Kolkata]".parse()?;
/// let upload = Upload::new("IMG_0002.JPG", FileBody::from_bytes(vec![0; 10])).modified_at(&taken);
/// library.upload(upload).await?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct Upload {
    filename: String,
    body: FileBody,
    modified_at: Option<ZonedDateTime>,
    time_zone_name: Option<String>,
}

impl Upload {
    /// Uploads a file under this name, which must not contain folders.
    pub fn new(filename: impl Into<String>, body: FileBody) -> Self {
        Self { filename: filename.into(), body, modified_at: None, time_zone_name: None }
    }

    /// Uploads a local file with its name and modification time.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Io`] if it cannot be opened, and [`ErrorKind::InvalidInput`] if its name is not Unicode.
    pub async fn from_path(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let name = path.file_name().and_then(|name| name.to_str());
        let name = name.ok_or_else(|| Error::invalid(UPLOAD, "the file name is not valid"))?;
        let (body, metadata) = FileBody::open(path).await?;
        let modified = metadata.modified().ok().and_then(|time| jiff::Timestamp::try_from(time).ok());
        let modified = modified.map(|time| time.to_zoned_datetime(TimeZone::system()));
        Ok(Self { modified_at: modified, ..Self::new(name, body) })
    }

    /// The modification time of the file. Apple uses it if the picture has no date. The default is now.
    ///
    /// If the picture has a date without a time zone, Apple reads it as UTC. Set `OffsetTimeOriginal` in the EXIF data
    /// before the upload if the time matters.
    #[must_use]
    pub fn modified_at(mut self, at: &ZonedDateTime) -> Self {
        self.modified_at = Some(at.clone());
        self
    }

    /// The name of the time zone, such as `Asia/Kolkata`. The default is the zone of
    /// [`modified_at`](Self::modified_at), or that of this machine.
    #[must_use]
    pub fn time_zone_name(mut self, name: impl Into<String>) -> Self {
        self.time_zone_name = Some(name.into());
        self
    }
}

/// The result of an upload.
#[must_use = "processing can still fail"]
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum UploadOutcome {
    /// Apple has the file and is processing it.
    Created(UploadJob),
    /// The personal library already had this file, possibly under another name. Apple does not check the Shared Library
    /// or Recently Deleted.
    ///
    /// If the file was uploaded only a moment ago, the photo may still be processing. `photo` finds it once it is
    /// ready.
    Duplicate(PhotoId),
}

impl UploadOutcome {
    /// The id of the photo, new or existing.
    pub fn photo_id(&self) -> &PhotoId {
        match self {
            Self::Created(job) => job.photo_id(),
            Self::Duplicate(id) => id,
        }
    }
}

/// A photo that Apple is processing.
#[derive(Clone)]
pub struct UploadJob {
    client: Arc<Client>,
    photo_id: PhotoId,
    id: String,
}

/// The status of an upload.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum UploadStatus {
    /// Apple is processing the file.
    #[non_exhaustive]
    Processing {
        /// The progress, from 0 to 99.
        percent: u8,
    },
    /// The photo is ready.
    Complete,
    /// Apple could not make a photo of the file.
    #[non_exhaustive]
    Failed {
        /// Apple's error code.
        code: i64,
    },
}

impl UploadJob {
    /// The id the photo will have.
    pub fn photo_id(&self) -> &PhotoId {
        &self.photo_id
    }

    /// Asks for the status.
    pub async fn status(&self) -> Result<UploadStatus> {
        let body = json!({ "uploadJobIds": [self.id] });
        let value = self.client.read(STATUS, Service::PhotosUpload, "uploadStatus", Some(&body)).await?;
        read_status(&value[&self.id])
    }

    /// Waits until the photo is ready.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::ProcessingFailed`] if Apple could not make a photo of the file, and [`ErrorKind::Timeout`] if it
    /// takes longer. After a timeout you can call this again.
    pub async fn wait(&self, timeout: Duration) -> Result<()> {
        let poll = async {
            let mut pause = Duration::from_millis(250);
            loop {
                match self.status().await? {
                    UploadStatus::Complete => return Ok(()),
                    UploadStatus::Failed { code } => {
                        let error = Error::new(ErrorKind::ProcessingFailed, STATUS);
                        return Err(error.with_detail(format!("Apple's code {code}")));
                    }
                    UploadStatus::Processing { .. } => tokio::time::sleep(pause).await,
                }
                pause = (pause * 2).min(Duration::from_secs(5));
            }
        };
        match tokio::time::timeout(timeout, poll).await {
            Ok(result) => result,
            Err(_) => Err(Error::new(ErrorKind::Timeout, STATUS)),
        }
    }
}

impl fmt::Debug for UploadJob {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UploadJob").field("photo_id", &self.photo_id).finish_non_exhaustive()
    }
}

fn read_status(value: &Value) -> Result<UploadStatus> {
    let error = &value["errorCode"];
    // Other services write their codes as text.
    let code = error.as_i64().or_else(|| error.as_str()?.trim().parse().ok());
    match (code, value["progress"].as_f64()) {
        (Some(code), _) => Ok(UploadStatus::Failed { code }),
        _ if !error.is_null() => Err(Error::unexpected(STATUS, "the error code is not a number")),
        (_, Some(progress)) if progress >= 100. => Ok(UploadStatus::Complete),
        // The cast saturates.
        (_, Some(progress)) => Ok(UploadStatus::Processing { percent: progress as u8 }),
        _ => Err(Error::unexpected(STATUS, "the upload is missing")),
    }
}

/// Uploads a file to the zone of a library, and creates a photo from it.
pub(super) async fn upload(client: &Arc<Client>, zone_name: &str, upload: Upload) -> Result<UploadOutcome> {
    let Upload { filename, body, modified_at, time_zone_name } = upload;
    if !is_bare_name(&filename) {
        return Err(Error::invalid(UPLOAD, "a file name must not be empty or contain folders or control characters"));
    }
    body.check(UPLOAD)?;
    let modified_at = modified_at.unwrap_or_else(ZonedDateTime::now);
    let time_zone_name = time_zone_name.unwrap_or_else(|| default_time_zone_name(modified_at.time_zone()));

    let key = uuid::Uuid::new_v4().to_string();
    let request = json!({ "zoneName": zone_name, "assets": { &key: body.size() } });
    let value = client.read(UPLOAD, Service::PhotosUpload, "createUploadUrl", Some(&request)).await;
    let value = value.map_err(unsupported_file)?;
    let url = value["uploadUrls"][&key].as_str();
    let url = url.ok_or_else(|| Error::unexpected(UPLOAD, "the upload URL is missing"))?;

    let sent = send_file(client, UPLOAD, url, body).await.map_err(unsupported_file)?;
    if !sent.is_confirmed {
        // Not an error: Apple gets the receipt back and can check it.
        tracing::warn!(operation = UPLOAD, "the receipt has no size or no fingerprint");
    }

    let request = json!({
        "zoneName": zone_name,
        "localTimeZoneId": time_zone_name,
        "importGroup": key,
        "files": [{
            "fileName": filename,
            "lastModDate": modified_at.timestamp().as_millisecond(),
            // As in browsers: the offset of UTC from local time.
            "timeZoneOffset": -modified_at.offset().seconds() / 60,
            "singleFileUploadRequest": sent.receipt,
        }],
    });
    let mut attempts = client.attempts();
    let value = loop {
        let result = {
            let _guard = client.changes.lock().await;
            client.call(UPLOAD, Service::PhotosUpload, "putAsset", Some(&request)).await
        };
        match result {
            // Not retried after it was sent. If only the answer was lost, uploading again finds the photo.
            Err(error) if error.is_worth_sending() => attempts.pause(error).await?,
            result => break result.map_err(unsupported_file)?,
        }
    };
    Ok(match read_created(&value[0])? {
        (photo_id, Some(id)) => UploadOutcome::Created(UploadJob { client: client.clone(), photo_id, id }),
        (photo_id, None) => UploadOutcome::Duplicate(photo_id),
    })
}

fn default_time_zone_name(zone: &TimeZone) -> String {
    let name = zone.iana_name().map(str::to_owned);
    name.or_else(|| TimeZone::system().iana_name().map(str::to_owned)).unwrap_or_else(|| "UTC".to_owned())
}

/// 413 and 415 are only about the file in the request that creates the photo.
fn unsupported_file(error: Error) -> Error {
    let about_the_file = error.kind() == ErrorKind::Refused && matches!(error.status(), Some(413 | 415));
    if about_the_file { error.with_kind(ErrorKind::UnsupportedFile) } else { error }
}

/// Returns the id of the photo, and a job if it is new.
fn read_created(value: &Value) -> Result<(PhotoId, Option<String>)> {
    let answer = &value["response"];
    let names = || Some(PhotoId::new(value["cplAsset"].as_str()?, value["cplMaster"].as_str()?));
    let unexpected = || Error::unexpected(UPLOAD, "the photo is missing");
    match answer["status"].as_u64().unwrap_or(200) {
        // A duplicate. The answer has the id of the existing photo.
        409 => Ok((names().ok_or_else(unexpected)?, None)),
        status if status >= 400 => {
            let status = u16::try_from(status).unwrap_or(u16::MAX);
            Err(unsupported_file(Error::from_status(UPLOAD, status, &answer.to_string())))
        }
        _ => {
            let job = value["uploadJobId"].as_str().ok_or_else(unexpected)?;
            Ok((names().ok_or_else(unexpected)?, Some(job.to_owned())))
        }
    }
}

/// A file that Apple has received.
pub(super) struct SentFile {
    /// Apple's receipt, needed to create something from the file.
    pub receipt: Value,
    pub size: u64,
    pub fingerprint: Fingerprint,
    /// Whether the receipt has the correct size and fingerprint.
    pub is_confirmed: bool,
}

/// Sends a file, and compares Apple's receipt with what was sent.
pub(super) async fn send_file(client: &Client, operation: &'static str, url: &str, body: FileBody) -> Result<SentFile> {
    let (size, expected) = (body.size(), body.expected());
    let progress = Arc::new(Mutex::new(Progress::default()));
    let activity = Activity::start();
    let body = MeteredBody::new(body, progress.clone(), activity.clone());
    let answer = client.send_file(operation, url, size, reqwest::Body::wrap_stream(body), &activity).await;

    let progress = std::mem::take(&mut *progress.lock().unwrap_or_else(PoisonError::into_inner));
    if let Some(error) = progress.error {
        // The HTTP client reports an error of the body as a broken connection.
        return Err(Error::io(operation, error));
    }
    let mut value = answer?;
    let receipt = value.get_mut("singleFile").map(Value::take).filter(Value::is_object);
    // Either can be missing, but not wrong.
    let makes_sense = |receipt: &Value| {
        let (size, checksum) = (&receipt["size"], &receipt["fileChecksum"]);
        (size.is_null() || size.is_u64()) && (checksum.is_null() || checksum.is_string())
    };
    let receipt = receipt.filter(makes_sense);
    let receipt = receipt.ok_or_else(|| Error::unexpected(operation, "the receipt is missing"))?;
    let Some(fingerprint) = progress.fingerprint else {
        return Err(Error::new(ErrorKind::Incomplete, operation).with_detail("Apple did not read the whole file"));
    };
    if expected.is_some_and(|expected| expected != fingerprint) {
        return Err(Error::new(ErrorKind::FingerprintMismatch, operation));
    }
    let received = receipt["size"].as_u64();
    if let Some(received) = received.filter(|received| *received != size) {
        let detail = format!("Apple received {received} of {size} bytes");
        return Err(Error::new(ErrorKind::Incomplete, operation).with_detail(detail));
    }
    // A fingerprint in an unknown format cannot be compared.
    let checksum = receipt["fileChecksum"].as_str().and_then(Fingerprint::parse);
    if checksum.is_some_and(|checksum| checksum != fingerprint) {
        return Err(Error::new(ErrorKind::Incomplete, operation).with_detail("the fingerprint is different"));
    }
    let is_confirmed = received.is_some() && checksum.is_some();
    Ok(SentFile { receipt, size, fingerprint, is_confirmed })
}

/// What a [`MeteredBody`] reports to the sender.
#[derive(Default)]
struct Progress {
    error: Option<io::Error>,
    /// The fingerprint, once the whole file was passed on.
    fingerprint: Option<Fingerprint>,
}

/// A body that counts and fingerprints its content.
struct MeteredBody {
    body: FileBody,
    /// The stream has ended.
    ended: bool,
    /// Read from the stream but not passed on yet.
    piece: Bytes,
    handed_over: u64,
    fingerprinter: Option<Fingerprinter>,
    progress: Arc<Mutex<Progress>>,
    activity: Activity,
}

impl MeteredBody {
    fn new(body: FileBody, progress: Arc<Mutex<Progress>>, activity: Activity) -> Self {
        let fingerprinter = Some(Fingerprinter::new());
        Self { body, ended: false, piece: Bytes::new(), handed_over: 0, fingerprinter, progress, activity }
    }

    fn progress(&self) -> std::sync::MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn fail(&mut self, error: io::Error) -> Poll<Option<io::Result<Bytes>>> {
        self.fingerprinter = None;
        self.progress().error = Some(error);
        Poll::Ready(Some(Err(io::Error::other("the body failed"))))
    }
}

impl Stream for MeteredBody {
    type Item = io::Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = &mut *self;
        if this.fingerprinter.is_none() {
            return Poll::Ready(None);
        }
        let size = this.body.size();
        // Hold back the last piece until the stream has ended. Once the announced size is reached nobody polls again,
        // and a stream that is too long would go unnoticed.
        while !this.ended && (this.piece.is_empty() || this.handed_over + this.piece.len() as u64 == size) {
            match ready!(this.body.poll_stream(cx)) {
                Some(Ok(bytes)) if bytes.is_empty() => {}
                Some(Ok(bytes)) if this.piece.is_empty() => {
                    if bytes.len() as u64 > size - this.handed_over {
                        return this.fail(wrong_length("longer"));
                    }
                    this.piece = bytes;
                }
                Some(Ok(_)) => return this.fail(wrong_length("longer")),
                Some(Err(error)) => return this.fail(error),
                None if this.handed_over + this.piece.len() as u64 != size => {
                    return this.fail(wrong_length("shorter"));
                }
                None => this.ended = true,
            }
        }
        let piece = this.piece.split_to(this.piece.len().min(PIECE_SIZE));
        this.handed_over += piece.len() as u64;
        this.activity.touch();
        if let Some(fingerprinter) = &mut this.fingerprinter {
            fingerprinter.update(&piece);
        }
        if this.handed_over == size {
            let fingerprint = this.fingerprinter.take().map(Fingerprinter::finish);
            this.progress().fingerprint = fingerprint;
        }
        Poll::Ready(Some(Ok(piece)))
    }
}

fn wrong_length(how: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("the file is {how} than its size"))
}

#[cfg(test)]
mod tests {
    use futures_util::{FutureExt, StreamExt, stream};

    use super::*;

    /// Returns the output of a body, its error and its fingerprint.
    fn meter(size: u64, pieces: Vec<io::Result<&'static [u8]>>) -> (Vec<usize>, Progress) {
        let body = FileBody::from_stream(size, stream::iter(pieces).map(|piece| piece.map(Bytes::from_static)));
        let progress = Arc::new(Mutex::new(Progress::default()));
        let metered = MeteredBody::new(body, progress.clone(), Activity::start());
        let pieces: Vec<_> = metered.collect().now_or_never().unwrap();
        let sizes = pieces.iter().filter_map(|piece| piece.as_ref().ok()).map(Bytes::len).collect();
        let progress = std::mem::take(&mut *progress.lock().unwrap());
        assert_eq!(pieces.iter().any(Result::is_err), progress.error.is_some());
        (sizes, progress)
    }

    #[test]
    fn a_body_is_cut_and_fingerprinted() {
        static FILE: [u8; 150_000] = [7; 150_000];
        let (sizes, progress) = meter(150_000, vec![Ok(&FILE)]);
        assert_eq!(sizes, [65_536, 65_536, 18_928]);
        assert_eq!(progress.fingerprint, Some(Fingerprint::of(&FILE)));
        let (sizes, progress) = meter(5, vec![Ok(b"a "), Ok(b""), Ok(b"raw"), Ok(b"")]);
        assert_eq!(sizes, [2, 3]);
        assert_eq!(progress.fingerprint, Some(Fingerprint::of(b"a raw")));
    }

    /// An error of the caller's stream must not look like a connection error.
    #[test]
    fn a_body_of_another_length_is_an_error_of_the_caller() {
        for (size, pieces, words) in [
            (4, vec![Ok(b"abc".as_slice())], "shorter"),
            (2, vec![Ok(b"abc".as_slice())], "longer"),
            (3, vec![Ok(b"abc".as_slice()), Ok(b"d")], "longer"),
            (3, vec![Ok(b"ab"), Err(io::Error::other("mine"))], "mine"),
            (3, vec![], "shorter"),
        ] {
            let (_, progress) = meter(size, pieces);
            assert!(progress.error.unwrap().to_string().contains(words), "{words}");
            assert_eq!(progress.fingerprint, None);
        }
    }

    #[test]
    fn a_photo_is_new_or_was_there() {
        let id = PhotoId::new("A", "M");
        let new = json!({ "uploadJobId": "J", "cplAsset": "A", "cplMaster": "M", "response": { "status": 200 } });
        assert_eq!(read_created(&new).unwrap(), (id.clone(), Some("J".into())));
        let old = json!({ "cplAsset": "A", "cplMaster": "M", "response": { "status": 409, "errorMessage": "dup" } });
        assert_eq!(read_created(&old).unwrap(), (id, None));
        let raw = json!({ "response": { "status": 415, "errorMessage": "unsupported file type" } });
        let error = read_created(&raw).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::UnsupportedFile);
        assert!(error.to_string().ends_with("unsupported file type"), "{error}");
        assert!(read_created(&json!({ "response": { "status": 503 } })).unwrap_err().is_transient());
        assert_eq!(read_created(&json!({})).unwrap_err().kind(), ErrorKind::UnexpectedAnswer);
    }

    #[test]
    fn statuses() {
        assert_eq!(read_status(&json!({ "progress": 100 })).unwrap(), UploadStatus::Complete);
        assert_eq!(read_status(&json!({ "progress": 99.9 })).unwrap(), UploadStatus::Processing { percent: 99 });
        assert_eq!(read_status(&json!({ "progress": -5 })).unwrap(), UploadStatus::Processing { percent: 0 });
        assert_eq!(read_status(&json!({ "errorCode": 404 })).unwrap(), UploadStatus::Failed { code: 404 });
        let in_text = json!({ "progress": 100, "errorCode": "-13" });
        assert_eq!(read_status(&in_text).unwrap(), UploadStatus::Failed { code: -13 });
        assert!(read_status(&json!({ "progress": 100, "errorCode": "BAD" })).is_err());
        assert!(read_status(&json!(null)).is_err());
    }
}
