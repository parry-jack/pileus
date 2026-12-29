//! The account: signing in, and the session.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use pileus::{CodeDelivery, Endpoints, ICloudBuilder, SecurityKeyAssertion, SignIn, WebAccess};
use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyBytes;

use crate::albums::{self, Album};
use crate::photos::Library;
use crate::run::{Owned, Secret, call, forked, raise, seconds};

/// State shared by all objects of one `ICloud`.
pub(crate) struct Account {
    pid: u32,
    closed: AtomicBool,
    /// Every sign-in uses a clone of it, so that all of them respect the same rate limit.
    builder: ICloudBuilder,
    /// `None` until the first sign-in. Only locked with the GIL held, and briefly.
    signed_in: Mutex<Option<SignedIn>>,
}

struct SignedIn {
    icloud: Owned<pileus::ICloud>,
    /// Incremented with every sign-in.
    generation: u64,
}

impl Account {
    /// Fails after `close`, and in a forked child.
    pub(crate) fn check(&self, py: Python<'_>) -> PyResult<()> {
        if self.pid != std::process::id() {
            return Err(forked());
        }
        if self.closed.load(Ordering::Relaxed) {
            return Err(make(py, "closed"));
        }
        Ok(())
    }

    /// Fails if a library is from an earlier sign-in.
    pub(crate) fn check_generation(&self, py: Python<'_>, generation: u64) -> PyResult<()> {
        self.check(py)?;
        if self.lock().as_ref().is_some_and(|current| current.generation == generation) {
            return Ok(());
        }
        let words = "this library is from an earlier sign-in: get it from ICloud.photos again";
        Err(PyRuntimeError::new_err(words))
    }

    fn lock(&self) -> MutexGuard<'_, Option<SignedIn>> {
        self.signed_in.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn sign_in_is_complete(&self, icloud: pileus::ICloud) {
        let mut signed_in = self.lock();
        let generation = signed_in.as_ref().map_or(0, |earlier| earlier.generation) + 1;
        let earlier = signed_in.replace(SignedIn { icloud: Owned::new(icloud), generation });
        drop(signed_in);
        drop(earlier);
    }

    fn icloud(&self) -> PyResult<Option<(pileus::ICloud, u64)>> {
        if self.pid != std::process::id() {
            return Err(forked());
        }
        self.lock().as_ref().map(|current| Ok((current.icloud.get()?.clone(), current.generation))).transpose()
    }

    /// The signed-in account, or `SignedOutError`.
    pub(crate) fn signed_in(&self, py: Python<'_>) -> PyResult<(pileus::ICloud, u64)> {
        self.check(py)?;
        self.icloud()?.ok_or_else(|| make(py, "nobody_signed_in"))
    }
}

/// Creates an exception through `_errors.py`.
fn make(py: Python<'_>, what: &str) -> PyErr {
    let make = || py.import("pileus._errors")?.getattr(what)?.call0();
    make().map_or_else(|error| error, PyErr::from_value)
}

#[pyclass(frozen, module = "pileus._core")]
pub(crate) struct ICloud {
    account: Arc<Account>,
}

#[pymethods]
impl ICloud {
    #[new]
    fn new(
        py: Python<'_>,
        session: Option<&Bound<'_, Session>>,
        timeout: f64,
        endpoints: Option<(String, String, String)>,
    ) -> PyResult<Self> {
        let timeout = seconds(timeout)?;
        if timeout.is_zero() {
            return Err(PyValueError::new_err("the timeout must be more than 0 seconds"));
        }
        let (default, others) = (Endpoints::default(), endpoints);
        let endpoints = match &others {
            Some((auth, setup, home)) => {
                default.with_auth(auth).and_then(|own| own.with_setup(setup)).and_then(|own| own.with_home(home))
            }
            None => Ok(default),
        };
        let endpoints = endpoints.map_err(|error| raise(py, &error))?;
        let builder = pileus::ICloud::builder().timeout(timeout).endpoints(endpoints);
        let icloud = session.map(|session| builder.clone().restore(session.get().0.clone())).transpose();
        let icloud = icloud.map_err(|error| raise(py, &error))?;
        let signed_in = icloud.map(|icloud| SignedIn { icloud: Owned::new(icloud), generation: 0 });
        let (pid, closed) = (std::process::id(), AtomicBool::new(false));
        Ok(Self { account: Arc::new(Account { pid, closed, builder, signed_in: Mutex::new(signed_in) }) })
    }

    fn check(&self, py: Python<'_>) -> PyResult<()> {
        self.account.check(py)
    }

    fn close(&self) {
        self.account.closed.store(true, Ordering::Relaxed);
    }

    fn session(&self) -> PyResult<Option<Session>> {
        Ok(self.account.icloud()?.map(|(icloud, _)| Session(icloud.session())))
    }

    /// Returns `None` once signed in, or a challenge.
    fn sign_in<'py>(
        &self,
        py: Python<'py>,
        apple_account: &Bound<'py, Secret>,
        password: &Bound<'py, Secret>,
    ) -> PyResult<Option<Bound<'py, PyAny>>> {
        let mut builder = self.account.builder.clone();
        // An earlier session often makes the second factor unnecessary.
        if let Some((earlier, _)) = self.account.icloud()? {
            builder = builder.trusted_by(&earlier.session());
        }
        let account = self.account.clone();
        match call(py, &self.account, builder.sign_in(apple_account.get().text(), password.get().text()))? {
            SignIn::Complete(icloud) => {
                account.sign_in_is_complete(icloud);
                Ok(None)
            }
            SignIn::CodeRequired(challenge) => {
                let challenge = CodeChallenge { account, challenge: Owned::new(challenge) };
                Ok(Some(Bound::new(py, challenge)?.into_any()))
            }
            SignIn::SecurityKeyRequired(challenge) => {
                let challenge = SecurityKeyChallenge { account, challenge: Owned::new(challenge) };
                Ok(Some(Bound::new(py, challenge)?.into_any()))
            }
            _ => Err(PyRuntimeError::new_err("unknown kind of second factor")),
        }
    }

    fn refresh(&self, py: Python<'_>) -> PyResult<()> {
        let (icloud, _) = self.account.signed_in(py)?;
        call(py, &self.account, icloud.refresh())
    }

    fn web_access(&self, py: Python<'_>) -> PyResult<&'static str> {
        let (icloud, _) = self.account.signed_in(py)?;
        match call(py, &self.account, icloud.web_access())? {
            WebAccess::Allowed => Ok("allowed"),
            WebAccess::Disabled => Ok("disabled"),
            WebAccess::ApprovalRequired => Ok("approval_required"),
            other => Err(PyRuntimeError::new_err(format!("unknown web access {other:?}"))),
        }
    }

    fn libraries(&self, py: Python<'_>) -> PyResult<Vec<Library>> {
        let (icloud, generation) = self.account.signed_in(py)?;
        let libraries = call(py, &self.account, icloud.photos().libraries())?;
        let library = |library| Library::new(self.account.clone(), generation, library);
        Ok(libraries.into_iter().map(library).collect())
    }

    fn personal_library(&self, py: Python<'_>) -> PyResult<Library> {
        let (icloud, generation) = self.account.signed_in(py)?;
        let library = call(py, &self.account, icloud.photos().personal_library())?;
        Ok(Library::new(self.account.clone(), generation, library))
    }

    fn create_album(&self, py: Python<'_>, name: &str, album_id: String) -> PyResult<Album> {
        albums::create(py, &self.account, name, album_id)
    }

    fn album(&self, py: Python<'_>, album_id: String) -> PyResult<Option<Album>> {
        albums::find(py, &self.account, album_id)
    }
}

/// A session. It is plain data, so it also works in a forked child.
#[pyclass(frozen, eq, module = "pileus._core")]
#[derive(PartialEq)]
pub(crate) struct Session(pileus::Session);

#[pymethods]
impl Session {
    #[staticmethod]
    fn from_json(py: Python<'_>, json: &Bound<'_, Secret>) -> PyResult<Self> {
        pileus::Session::from_json(json.get().text()).map(Self).map_err(|error| raise(py, &error))
    }

    /// Reads the content of a file.
    #[staticmethod]
    fn from_bytes(py: Python<'_>, json: &[u8]) -> PyResult<Self> {
        let json = std::str::from_utf8(json).unwrap_or_default();
        pileus::Session::from_json(json).map(Self).map_err(|error| raise(py, &error))
    }

    fn to_json(&self) -> String {
        self.0.to_json()
    }

    #[getter]
    fn apple_account(&self) -> &str {
        self.0.apple_account()
    }
}

#[pyclass(frozen, module = "pileus._core")]
pub(crate) struct CodeChallenge {
    account: Arc<Account>,
    challenge: Owned<pileus::CodeChallenge>,
}

impl CodeChallenge {
    fn phone(&self, id: i64) -> PyResult<&pileus::PhoneNumber> {
        let phone = self.challenge.get()?.phone_numbers().iter().find(|phone| phone.id() == id);
        phone.ok_or_else(|| PyValueError::new_err("this is not one of the phone_numbers of this challenge"))
    }
}

#[pymethods]
impl CodeChallenge {
    fn phone_numbers(&self) -> PyResult<Vec<(i64, &str)>> {
        Ok(self.challenge.get()?.phone_numbers().iter().map(|phone| (phone.id(), phone.masked())).collect())
    }

    fn request_code(&self, py: Python<'_>) -> PyResult<&'static str> {
        match call(py, &self.account, self.challenge.get()?.request_code())? {
            CodeDelivery::Sent => Ok("sent"),
            CodeDelivery::Declined => Ok("declined"),
            other => Err(PyRuntimeError::new_err(format!("unknown delivery {other:?}"))),
        }
    }

    fn submit_code(&self, py: Python<'_>, code: &Bound<'_, Secret>) -> PyResult<()> {
        let icloud = call(py, &self.account, self.challenge.get()?.submit_code(code.get().text()))?;
        self.account.sign_in_is_complete(icloud);
        Ok(())
    }

    fn request_sms(&self, py: Python<'_>, phone_id: i64) -> PyResult<()> {
        call(py, &self.account, self.challenge.get()?.request_sms(self.phone(phone_id)?))
    }

    fn submit_sms_code(&self, py: Python<'_>, phone_id: i64, code: &Bound<'_, Secret>) -> PyResult<()> {
        let (phone, code) = (self.phone(phone_id)?, code.get().text());
        let icloud = call(py, &self.account, self.challenge.get()?.submit_sms_code(phone, code))?;
        self.account.sign_in_is_complete(icloud);
        Ok(())
    }
}

#[pyclass(frozen, module = "pileus._core")]
pub(crate) struct SecurityKeyChallenge {
    account: Arc<Account>,
    challenge: Owned<pileus::SecurityKeyChallenge>,
}

#[pymethods]
impl SecurityKeyChallenge {
    fn relying_party_id(&self) -> PyResult<&str> {
        Ok(self.challenge.get()?.relying_party_id())
    }

    fn credential_ids<'py>(&self, py: Python<'py>) -> PyResult<Vec<Bound<'py, PyBytes>>> {
        Ok(self.challenge.get()?.credential_ids().iter().map(|id| PyBytes::new(py, id)).collect())
    }

    fn client_data<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyBytes>> {
        Ok(PyBytes::new(py, self.challenge.get()?.client_data()))
    }

    fn client_data_hash<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyBytes>> {
        Ok(PyBytes::new(py, self.challenge.get()?.client_data_hash()))
    }

    fn submit(
        &self,
        py: Python<'_>,
        credential_id: &[u8],
        authenticator_data: &[u8],
        signature: &[u8],
        user_handle: &[u8],
    ) -> PyResult<()> {
        let assertion = SecurityKeyAssertion::new(credential_id.into(), authenticator_data.into(), signature.into());
        let assertion = assertion.user_handle(user_handle.into());
        let icloud = call(py, &self.account, self.challenge.get()?.submit(assertion))?;
        self.account.sign_in_is_complete(icloud);
        Ok(())
    }
}
