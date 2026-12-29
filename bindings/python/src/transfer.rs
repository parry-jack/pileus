//! Moves file content between the library and the calling thread, in pieces.

use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::Mutex;
use std::time::Instant;

use bytes::Bytes;
use futures_util::{StreamExt, stream};
use pileus::photos::{self, Download, FileBody, Library, PhotoFile, PhotoId};
use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use pyo3::types::PyBytes;
use tempfile::TempPath;
use tokio::sync::mpsc;
use tokio::time::{Instant as Deadline, sleep, timeout_at};

use crate::account::Account;
use crate::records::FileInfo;
use crate::run::{Owned, TICK, call, detached, os_error, raise, runtime};

/// How much of a download is collected before it is written.
const WRITE_SIZE: usize = 256 * 1024;

/// Calls `progress` about ten times a second, even without progress, since raising an exception is how a caller stops a
/// transfer.
struct Progress<'py> {
    callback: Option<Bound<'py, PyAny>>,
    total: u64,
    last: Option<Instant>,
}

impl<'py> Progress<'py> {
    fn new(callback: Option<Bound<'py, PyAny>>, total: u64) -> Self {
        Self { callback, total, last: None }
    }

    fn report(&mut self, done: u64) -> PyResult<()> {
        if self.last.is_some_and(|last| last.elapsed() < TICK) { Ok(()) } else { self.report_now(done) }
    }

    fn report_now(&mut self, done: u64) -> PyResult<()> {
        if let Some(callback) = &self.callback {
            callback.call1((done, self.total))?;
        }
        self.last = Some(Instant::now());
        Ok(())
    }
}

/// The source of an upload.
pub(crate) struct Source<'py> {
    /// Returns the next piece, or empty bytes at the end.
    pub read: Bound<'py, PyAny>,
    pub size: u64,
    pub progress: Option<Bound<'py, PyAny>>,
}

/// What a transfer needs from the calling thread.
enum Event<T> {
    Done(T),
    /// The library wants more bytes.
    Wanted,
    Tick,
}

/// Runs a call that sends a file. Reads the source on the calling thread with the GIL, when the library needs more. An
/// exception from `read` or `progress` ends the call.
pub(crate) fn send<T: Send, F: Future<Output = pileus::Result<T>> + Send>(
    py: Python<'_>,
    account: &Account,
    source: Source<'_>,
    start: impl FnOnce(FileBody) -> F,
) -> PyResult<T> {
    account.check(py)?;
    let runtime = runtime(py)?;
    let Source { read, size, progress } = source;
    let mut progress = Progress::new(progress, size);

    let (want, mut wanted) = mpsc::unbounded_channel::<()>();
    let (give, given) = mpsc::unbounded_channel::<Bytes>();
    let pieces = stream::unfold((want, given), |(want, mut given)| async move {
        want.send(()).ok()?;
        let piece = given.recv().await.filter(|piece| !piece.is_empty())?;
        Some((io::Result::Ok(piece), (want, given)))
    });
    // Declared after the channels, so that it is dropped first: after an error of the source, the body must not look
    // complete.
    let mut future = pin!(start(FileBody::from_stream(size, pieces.fuse())));
    let mut sent = 0;
    loop {
        let event = async {
            tokio::select! {
                biased;
                output = future.as_mut() => Event::Done(output),
                Some(()) = wanted.recv() => Event::Wanted,
                () = sleep(TICK) => Event::Tick,
            }
        };
        match detached(py, || runtime.block_on(event))? {
            Event::Done(output) => {
                let output = output.map_err(|error| raise(py, &error))?;
                // Nothing is sent if the RAW is already attached.
                if sent == size {
                    progress.report_now(sent)?;
                }
                return Ok(output);
            }
            Event::Wanted => {
                // The earlier pieces have been sent when more is requested.
                progress.report(sent)?;
                let piece = read.call0()?;
                let piece = Bytes::copy_from_slice(piece.cast::<PyBytes>()?.as_bytes());
                sent += piece.len() as u64;
                // If the receiver is gone, the call is about to end with its own error.
                let _ = give.send(piece);
            }
            Event::Tick => progress.report(sent)?,
        }
        py.check_signals()?;
        account.check(py)?;
    }
}

/// The target of a download.
pub(crate) enum Sink<'py> {
    /// A file under a temporary name. `temporary` deletes it, which a forked child must not do.
    File { file: File, temporary: Owned<TempPath>, path: PathBuf, overwrite: bool },
    /// Passes the bytes to `write`.
    Write(Bound<'py, PyAny>),
}

impl Sink<'_> {
    /// Creates a temporary file in the target folder. It is deleted unless `finish` renames it.
    pub(crate) fn file(py: Python<'_>, path: PathBuf, overwrite: bool) -> PyResult<Self> {
        let made = detached(py, || create_temporary(&path))?;
        let (file, temporary) = made.map_err(|error| os_error(&error, &path))?;
        Ok(Self::File { file, temporary: Owned::new(temporary), path, overwrite })
    }

    fn write(&mut self, py: Python<'_>, bytes: &[u8]) -> PyResult<()> {
        match self {
            Self::File { file, path, .. } => {
                detached(py, || file.write_all(bytes))?.map_err(|error| os_error(&error, path))
            }
            Self::Write(write) => write.call1((PyBytes::new(py, bytes),)).map(drop),
        }
    }

    fn finish(self, py: Python<'_>) -> PyResult<()> {
        let Self::File { file, temporary, path, overwrite } = self else { return Ok(()) };
        let temporary = temporary.take()?;
        let finish = || {
            // Otherwise a power failure could leave an empty file under the final name.
            file.sync_all()?;
            drop(file);
            let named = if overwrite { temporary.persist(&path) } else { temporary.persist_noclobber(&path) };
            named.map_err(|error| error.error)?;
            // Sync the folder too, so that the name is on the disk. The file is complete already, so a system that
            // cannot do this is no error.
            if let Some(folder) = path.parent() {
                let _ = File::open(folder).and_then(|folder| folder.sync_all());
            }
            Ok::<_, io::Error>(())
        };
        detached(py, finish)?.map_err(|error| os_error(&error, &path))
    }
}

/// `tempfile` wraps errors and loses their number, which decides the type of the exception.
fn create_temporary(path: &Path) -> io::Result<(File, TempPath)> {
    let folder = path.parent().unwrap_or(path);
    let mut code = None;
    let made = tempfile::Builder::new().prefix(".icloud-").make_in(folder, |path| {
        let file = File::options().write(true).create_new(true).open(path);
        code = file.as_ref().err().and_then(io::Error::raw_os_error);
        file
    });
    match made {
        Ok(made) => Ok(made.into_parts()),
        Err(error) => Err(code.map_or(error, io::Error::from_raw_os_error)),
    }
}

/// Downloads on the calling thread. An exception from `write` or `progress` ends it.
pub(crate) fn receive(
    py: Python<'_>,
    account: &Account,
    library: &Library,
    id: &PhotoId,
    file: PhotoFile,
    mut sink: Sink<'_>,
    progress: Option<Bound<'_, PyAny>>,
) -> PyResult<FileInfo> {
    let mut download = call(py, account, library.download(id, file))?;
    let runtime = runtime(py)?;
    let info = download.info().clone();
    let mut progress = Progress::new(progress, info.size);
    let mut received = 0;
    progress.report_now(received)?;
    loop {
        let (piece, ended) = detached(py, || runtime.block_on(next_piece(&mut download)))?;
        if !piece.is_empty() {
            sink.write(py, &piece)?;
            received += piece.len() as u64;
        }
        if ended.map_err(|error| raise(py, &error))? {
            break;
        }
        progress.report(received)?;
        py.check_signals()?;
        account.check(py)?;
    }
    progress.report_now(received)?;
    sink.finish(py)?;
    Ok((&info).into())
}

/// Collects what arrives within a moment. The second value is whether that was the end.
async fn next_piece(download: &mut Download) -> (Vec<u8>, pileus::Result<bool>) {
    let deadline = Deadline::now() + TICK;
    let mut piece = Vec::new();
    while piece.len() < WRITE_SIZE && Deadline::now() < deadline {
        match timeout_at(deadline, download.next()).await {
            Ok(Some(Ok(bytes))) => piece.extend_from_slice(&bytes),
            Ok(Some(Err(error))) => return (piece, Err(error)),
            Ok(None) => return (piece, Ok(true)),
            Err(_) => break,
        }
    }
    (piece, Ok(false))
}

/// Calculates the fingerprint of a file from its pieces.
#[pyclass(frozen, module = "pileus._core")]
pub(crate) struct Fingerprinter(Mutex<photos::Fingerprinter>);

#[pymethods]
impl Fingerprinter {
    #[new]
    fn new() -> Self {
        Self(Mutex::new(photos::Fingerprinter::new()))
    }

    fn update(&self, py: Python<'_>, data: &[u8]) -> PyResult<()> {
        // Never locked by another thread: the object does not leave the function that created it.
        detached(py, || self.0.lock().map(|mut inner| inner.update(data)).ok())?.ok_or_else(broken)
    }

    fn finish(&self) -> PyResult<String> {
        self.0.lock().map(|inner| inner.clone().finish().to_string()).map_err(|_| broken())
    }
}

fn broken() -> PyErr {
    PyRuntimeError::new_err("the fingerprint could not be calculated")
}
