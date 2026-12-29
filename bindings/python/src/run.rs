//! Runs futures from Python, and converts errors.

use std::error::Error as _;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::pin::pin;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use pileus::{Error, ErrorKind};
use pyo3::exceptions::{PyOSError, PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use pyo3::pybacked::PyBackedStr;
use pyo3::sync::PyOnceLock;
use pyo3::types::PyString;
use tokio::runtime::{Builder, Runtime};

use crate::account::Account;

/// How often a call checks for signals and for a closed `ICloud`.
pub(crate) const TICK: Duration = Duration::from_millis(100);

/// The runtime, with the id of its process. Threads do not survive a fork, so a child gets a new runtime. The old one
/// is leaked, since dropping it would wait for its threads.
///
/// The lock is only taken with the GIL held, as is a fork, so a child never finds it locked.
static RUNTIME: Mutex<Option<(u32, &'static Runtime)>> = Mutex::new(None);

pub(crate) fn runtime(_py: Python<'_>) -> PyResult<&'static Runtime> {
    let mut current = RUNTIME.lock().unwrap_or_else(PoisonError::into_inner);
    let pid = std::process::id();
    if let Some((_, runtime)) = current.filter(|(owner, _)| *owner == pid) {
        return Ok(runtime);
    }
    let runtime = Builder::new_multi_thread().worker_threads(2).thread_name("pileus").enable_all().build()?;
    let runtime = Box::leak(Box::new(runtime));
    *current = Some((pid, runtime));
    Ok(runtime)
}

/// A value that belongs to the runtime of this process.
///
/// A forked child must not even drop it, since that could wait for a lock that a thread of the parent held. There it is
/// leaked.
pub(crate) struct Owned<T> {
    pid: u32,
    /// `None` only while it is dropped or taken.
    value: Option<T>,
}

impl<T> Owned<T> {
    pub(crate) fn new(value: T) -> Self {
        Self { pid: std::process::id(), value: Some(value) }
    }

    pub(crate) fn get(&self) -> PyResult<&T> {
        self.value.as_ref().filter(|_| self.pid == std::process::id()).ok_or_else(forked)
    }

    pub(crate) fn take(mut self) -> PyResult<T> {
        if self.pid == std::process::id() { self.value.take().ok_or_else(forked) } else { Err(forked()) }
    }
}

impl<T> Drop for Owned<T> {
    fn drop(&mut self) {
        if self.pid != std::process::id() {
            std::mem::forget(self.value.take());
        }
    }
}

pub(crate) fn forked() -> PyErr {
    PyRuntimeError::new_err("this object belongs to the process that made it, and cannot be used after a fork")
}

/// Runs blocking work without the GIL, and catches panics.
pub(crate) fn detached<T: Send>(py: Python<'_>, work: impl FnOnce() -> T + Send) -> PyResult<T> {
    let outcome = py.detach(|| catch_unwind(AssertUnwindSafe(work)).ok());
    // Without the message of the panic, which could contain a secret.
    outcome.ok_or_else(|| PyRuntimeError::new_err("internal error in pileus: please report this bug"))
}

/// Runs a future on this thread, without the GIL. A signal handler that raises, or closing the account, drops the
/// future.
pub(crate) fn run<T: Send>(py: Python<'_>, account: &Account, future: impl Future<Output = T> + Send) -> PyResult<T> {
    account.check(py)?;
    let runtime = runtime(py)?;
    let mut future = pin!(future);
    loop {
        let tick = async { tokio::time::timeout(TICK, future.as_mut()).await };
        if let Ok(output) = detached(py, || runtime.block_on(tick))? {
            return Ok(output);
        }
        py.check_signals()?;
        account.check(py)?;
    }
}

/// Like [`run`], for fallible calls.
pub(crate) fn call<T: Send>(
    py: Python<'_>,
    account: &Account,
    future: impl Future<Output = pileus::Result<T>> + Send,
) -> PyResult<T> {
    run(py, account, future)?.map_err(|error| raise(py, &error))
}

/// Converts an error of the library to an exception.
pub(crate) fn raise(py: Python<'_>, error: &Error) -> PyErr {
    let source = error.source();
    if error.kind() == ErrorKind::Io {
        return match source.and_then(|source| source.downcast_ref::<io::Error>()).and_then(io::Error::raw_os_error) {
            Some(code) => io::Error::from_raw_os_error(code).into(),
            None => PyOSError::new_err(source.map_or_else(|| error.to_string(), ToString::to_string)),
        };
    }
    raise_as(py, &format!("{:?}", error.kind()), error)
}

/// Creates an exception through `make` in `_errors.py`.
pub(crate) fn raise_as(py: Python<'_>, kind: &str, error: &Error) -> PyErr {
    static MAKE: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
    let make = || {
        let details = (
            kind,
            error.to_string(),
            error.operation(),
            error.status(),
            error.retry_after().map(|wait| wait.as_secs_f64()),
            error.domain(),
            error.source().map(ToString::to_string),
        );
        MAKE.import(py, "pileus._errors", "make")?.call1(details)
    };
    make().map_or_else(|error| error, PyErr::from_value)
}

/// Converts an error of the file system to the same exception that Python would raise, with the number and the path.
pub(crate) fn os_error(error: &io::Error, path: &Path) -> PyErr {
    let text = error.to_string();
    let Some(code) = error.raw_os_error() else { return PyOSError::new_err(text) };
    let text = text.rsplit_once(" (os error").map_or(text.as_str(), |(words, _)| words).to_owned();
    // A `Path` would become a `pathlib.Path`, but Python uses a `str` here.
    let path = path.as_os_str().to_owned();
    if cfg!(windows) { PyOSError::new_err((0, text, path, code)) } else { PyOSError::new_err((code, text, path)) }
}

/// A secret text that Python code passes on. Error reporters that send local variables find nothing in it.
#[pyclass(frozen, module = "pileus._core")]
pub(crate) struct Secret(PyBackedStr);

impl Secret {
    pub(crate) fn text(&self) -> &str {
        &self.0
    }
}

#[pymethods]
impl Secret {
    /// Replaces the error of Python for invalid Unicode, which contains the text.
    #[new]
    fn new(what: &str, text: &Bound<'_, PyString>) -> PyResult<Self> {
        let invalid = |_| PyValueError::new_err(format!("{what} is not valid Unicode"));
        PyBackedStr::try_from(text.clone()).map(Self).map_err(invalid)
    }
}

/// The result of `__hash__`.
pub(crate) fn hash_of(value: &impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

/// Converts seconds to a duration of at most a year, which no clock overflows with.
pub(crate) fn seconds(seconds: f64) -> PyResult<Duration> {
    let limit = Duration::from_secs(365 * 24 * 60 * 60);
    if seconds.is_nan() || seconds < 0.0 {
        return Err(PyValueError::new_err("a time limit must not be negative"));
    }
    Ok(Duration::try_from_secs_f64(seconds).map_or(limit, |duration| duration.min(limit)))
}
