//! A photo library.

use std::path::PathBuf;
use std::sync::Arc;

use jiff::Timestamp;
use jiff::tz::{Offset, TimeZone};
use pileus::photos::{self, BatchOutcome, LibraryKind, Location, PhotoFile, PhotoId, RawUpload, Upload, UploadOutcome};
use pileus::{Error, ErrorKind};
use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;

use crate::account::Account;
use crate::records::{ChangedRecord, FileInfo, Photo};
use crate::run::{Owned, call, hash_of, raise, raise_as, run, seconds};
use crate::transfer::{Sink, Source, receive, send};

/// Asset id and master id.
pub(crate) type Id = (String, String);
/// Each photo, with an exception if it failed.
type Outcome<'py> = Vec<(String, String, Option<Bound<'py, PyAny>>)>;

#[pyclass(frozen, module = "pileus._core")]
pub(crate) struct Library {
    account: Arc<Account>,
    generation: u64,
    library: Owned<photos::Library>,
}

impl Library {
    pub(crate) fn new(account: Arc<Account>, generation: u64, library: photos::Library) -> Self {
        Self { account, generation, library: Owned::new(library) }
    }

    fn get(&self, py: Python<'_>) -> PyResult<&photos::Library> {
        self.account.check_generation(py, self.generation)?;
        self.library.get()
    }
}

pub(crate) fn photo_ids(ids: Vec<Id>) -> Vec<PhotoId> {
    ids.into_iter().map(|(asset_id, master_id)| PhotoId::new(asset_id, master_id)).collect()
}

fn photo_file(file: &str) -> PyResult<PhotoFile> {
    match file {
        "original" => Ok(PhotoFile::Original),
        "raw" => Ok(PhotoFile::Raw),
        "live_video" => Ok(PhotoFile::LiveVideo),
        "edited" => Ok(PhotoFile::Edited),
        "edited_video" => Ok(PhotoFile::EditedVideo),
        _ => Err(PyValueError::new_err("unknown PhotoFile")),
    }
}

fn outcome<'py>(py: Python<'py>, outcome: BatchOutcome) -> Outcome<'py> {
    let each = |(id, result): (PhotoId, Result<(), Error>)| {
        let error = result.err().map(|error| raise(py, &error).into_value(py).into_bound(py).into_any());
        (id.asset_id().to_owned(), id.master_id().to_owned(), error)
    };
    outcome.into_iter().map(each).collect()
}

#[pymethods]
impl Library {
    #[getter]
    fn id(&self) -> PyResult<&str> {
        Ok(self.library.get()?.id())
    }

    #[getter]
    fn kind(&self) -> PyResult<&'static str> {
        match self.library.get()?.kind() {
            LibraryKind::Personal => Ok("personal"),
            LibraryKind::Shared => Ok("shared"),
            other => Err(PyRuntimeError::new_err(format!("unknown library {other:?}"))),
        }
    }

    #[getter]
    fn is_owner(&self) -> PyResult<bool> {
        Ok(self.library.get()?.is_owner())
    }

    fn __eq__(&self, other: &Self) -> PyResult<bool> {
        Ok(self.library.get()? == other.library.get()?)
    }

    fn __hash__(&self) -> PyResult<u64> {
        Ok(hash_of(self.library.get()?))
    }

    fn changes(&self, py: Python<'_>, since: Option<String>) -> PyResult<(Vec<ChangedRecord>, String, bool)> {
        let since = since.map(Into::into);
        let page = call(py, &self.account, self.get(py)?.changes(since.as_ref()))?;
        let changes = page.changes.into_iter().map(Into::into).collect();
        Ok((changes, page.next_token.as_str().to_owned(), page.has_more))
    }

    fn photos(&self, py: Python<'_>, ids: Vec<Id>) -> PyResult<Vec<Photo>> {
        let ids = photo_ids(ids);
        let mut found = call(py, &self.account, self.get(py)?.photos(&ids))?;
        // In the order asked for.
        Ok(ids.iter().filter_map(|id| found.remove(id)).map(Into::into).collect())
    }

    /// Returns the photo, and the job if it is new.
    #[expect(clippy::too_many_arguments, reason = "only the Python half of this package calls it, by name")]
    fn upload(
        &self,
        py: Python<'_>,
        read: Bound<'_, PyAny>,
        size: u64,
        filename: String,
        modified_at: Option<(i64, i32)>,
        time_zone: Option<String>,
        progress: Option<Bound<'_, PyAny>>,
    ) -> PyResult<(Id, Option<UploadJob>)> {
        let modified_at = modified_at.map(|(microseconds, offset)| {
            let offset = Offset::from_seconds(offset)?;
            Ok::<_, jiff::Error>(Timestamp::from_microsecond(microseconds)?.to_zoned_datetime(TimeZone::fixed(offset)))
        });
        let modified_at = modified_at.transpose().map_err(|_| PyValueError::new_err("modified_at is out of range"))?;
        let library = self.get(py)?;
        let outcome = send(py, &self.account, Source { read, size, progress }, |body| {
            let mut upload = Upload::new(filename, body);
            if let Some(modified_at) = &modified_at {
                upload = upload.modified_at(modified_at);
            }
            if let Some(name) = time_zone {
                upload = upload.time_zone_name(name);
            }
            library.upload(upload)
        })?;
        let id = outcome.photo_id();
        let id = (id.asset_id().to_owned(), id.master_id().to_owned());
        match outcome {
            UploadOutcome::Created(job) => Ok((id, Some(UploadJob::new(self.account.clone(), job)))),
            UploadOutcome::Duplicate(_) => Ok((id, None)),
            _ => Err(PyRuntimeError::new_err("unknown upload outcome")),
        }
    }

    #[expect(clippy::too_many_arguments, reason = "only the Python half of this package calls it, by name")]
    fn attach_raw(
        &self,
        py: Python<'_>,
        photo_id: Id,
        read: Bound<'_, PyAny>,
        size: u64,
        type_id: String,
        width: u32,
        height: u32,
        fingerprint: Option<&str>,
        progress: Option<Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        let id = PhotoId::new(photo_id.0, photo_id.1);
        let fingerprint = fingerprint.map(str::parse).transpose().map_err(|error| raise(py, &error))?;
        let library = self.get(py)?;
        send(py, &self.account, Source { read, size, progress }, |mut body| {
            if let Some(fingerprint) = fingerprint {
                body = body.expect_fingerprint(fingerprint);
            }
            library.attach_raw(&id, RawUpload::new(type_id, width, height, body))
        })
    }

    fn copy_raw(&self, py: Python<'_>, source: Id, to: Id) -> PyResult<()> {
        let (source, to) = (PhotoId::new(source.0, source.1), PhotoId::new(to.0, to.1));
        call(py, &self.account, self.get(py)?.copy_raw(&source, &to))
    }

    /// Downloads to a new file.
    fn save(
        &self,
        py: Python<'_>,
        photo_id: Id,
        file: &str,
        path: PathBuf,
        overwrite: bool,
        progress: Option<Bound<'_, PyAny>>,
    ) -> PyResult<FileInfo> {
        let library = self.get(py)?;
        let sink = Sink::file(py, path, overwrite)?;
        receive(py, &self.account, library, &PhotoId::new(photo_id.0, photo_id.1), photo_file(file)?, sink, progress)
    }

    /// Downloads and passes the bytes to `write`.
    fn stream(
        &self,
        py: Python<'_>,
        photo_id: Id,
        file: &str,
        write: Bound<'_, PyAny>,
        progress: Option<Bound<'_, PyAny>>,
    ) -> PyResult<FileInfo> {
        let sink = Sink::Write(write);
        receive(
            py,
            &self.account,
            self.get(py)?,
            &PhotoId::new(photo_id.0, photo_id.1),
            photo_file(file)?,
            sink,
            progress,
        )
    }

    fn move_to<'py>(&self, py: Python<'py>, ids: Vec<Id>, to: &Self) -> PyResult<Outcome<'py>> {
        let ids = photo_ids(ids);
        let to = to.library.get()?;
        Ok(outcome(py, run(py, &self.account, self.get(py)?.move_to(to, &ids))?))
    }

    fn set_favorite<'py>(&self, py: Python<'py>, ids: Vec<Id>, favorite: bool) -> PyResult<Outcome<'py>> {
        let ids = photo_ids(ids);
        Ok(outcome(py, run(py, &self.account, self.get(py)?.set_favorite(&ids, favorite))?))
    }

    fn set_captions<'py>(&self, py: Python<'py>, captions: Vec<(Id, String)>) -> PyResult<Outcome<'py>> {
        let captions: Vec<_> =
            captions.into_iter().map(|((asset, master), caption)| (PhotoId::new(asset, master), caption)).collect();
        Ok(outcome(py, run(py, &self.account, self.get(py)?.set_captions(&captions))?))
    }

    /// Takes latitude and longitude.
    fn set_locations<'py>(&self, py: Python<'py>, locations: Vec<(Id, Option<(f64, f64)>)>) -> PyResult<Outcome<'py>> {
        let location = |((asset, master), degrees): (Id, Option<(f64, f64)>)| {
            let location = degrees.map(|(latitude, longitude)| Location::new(latitude, longitude)).transpose()?;
            Ok((PhotoId::new(asset, master), location))
        };
        let locations: Result<Vec<_>, Error> = locations.into_iter().map(location).collect();
        let locations = locations.map_err(|error| raise(py, &error))?;
        Ok(outcome(py, run(py, &self.account, self.get(py)?.set_locations(&locations))?))
    }

    fn delete<'py>(&self, py: Python<'py>, ids: Vec<Id>) -> PyResult<Outcome<'py>> {
        let ids = photo_ids(ids);
        Ok(outcome(py, run(py, &self.account, self.get(py)?.delete(&ids))?))
    }
}

/// A photo that Apple is processing.
#[pyclass(frozen, module = "pileus._core")]
pub(crate) struct UploadJob {
    account: Arc<Account>,
    job: Owned<photos::UploadJob>,
}

impl UploadJob {
    fn new(account: Arc<Account>, job: photos::UploadJob) -> Self {
        Self { account, job: Owned::new(job) }
    }
}

#[pymethods]
impl UploadJob {
    /// Waits until the photo is ready, or raises `ProcessingTimeoutError`.
    fn wait(&self, py: Python<'_>, timeout: f64) -> PyResult<()> {
        let result = run(py, &self.account, self.job.get()?.wait(seconds(timeout)?))?;
        result.map_err(|error| match error.kind() {
            ErrorKind::Timeout => raise_as(py, "ProcessingTimeout", &error),
            _ => raise(py, &error),
        })
    }
}

#[pyfunction]
pub(crate) fn raw_type_id(extension: &str) -> Option<&'static str> {
    photos::raw_type_id(extension)
}
