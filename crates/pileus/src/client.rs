//! The signed-in account, and how its session is renewed.

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use reqwest::Method;
use reqwest::header::CONTENT_LENGTH;
use serde_json::Value;

use crate::auth::session::SharedSession;
use crate::auth::{self, Account, Login, Session, SignIn};
use crate::error::{Error, ErrorKind, Result, error_code};
use crate::photos::Photos;
use crate::retry::{Attempts, RetryPolicy};
use crate::transport::{Activity, Endpoints, Transport, of_content_server};

/// The build number of icloud.com that requests claim to come from.
const BUILD: &str = "2646Build24";
/// For an answer, or for progress in a transfer.
const TIMEOUT: Duration = Duration::from_secs(60);
const REFRESH: &str = "refresh the session";

/// A signed-in Apple Account.
///
/// This is a handle: clones share the session, and their changes to a library run one after another. It can be used
/// from several tasks. Don't share a session between programs, since each would overwrite the other's changes.
///
/// If the session has expired, it is renewed once and the request is sent again. If that fails, this and all later
/// calls return [`ErrorKind::SignedOut`] without asking Apple, until [`refresh`](Self::refresh) is called.
///
/// ```no_run
/// # async fn example(json: &str) -> pileus::Result<()> {
/// use pileus::{ICloud, Session};
///
/// let icloud = ICloud::restore(Session::from_json(json)?)?;
/// for library in icloud.photos().libraries().await? {
///     println!("{:?}", library.kind());
/// }
/// let to_store = icloud.session().to_json();
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct ICloud {
    client: Arc<Client>,
}

/// Whether iCloud on the web is available for the account.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum WebAccess {
    /// It is on.
    Allowed,
    /// The setting "Access iCloud Data on the Web" is off.
    Disabled,
    /// Advanced Data Protection is on. Access has to be approved on a device, and ends after about an hour.
    ApprovalRequired,
}

impl ICloud {
    /// Returns a builder, to change the default settings.
    pub fn builder() -> ICloudBuilder {
        ICloudBuilder::default()
    }

    /// Signs in with a password.
    ///
    /// The first time, Apple usually asks for a second factor as well, see [`SignIn`].
    ///
    /// # Errors
    ///
    /// [`ErrorKind::WrongPassword`], [`ErrorKind::TooManyTries`], [`ErrorKind::AccountLocked`] or
    /// [`ErrorKind::OtherRegion`], and the errors of any call. Don't retry automatically: Apple locks an account
    /// after several wrong passwords.
    pub async fn sign_in(apple_account: &str, password: &str) -> Result<SignIn> {
        Self::builder().sign_in(apple_account, password).await
    }

    /// Continues a stored session. Sends no request, so it does not check whether the session is still valid.
    ///
    /// # Errors
    ///
    /// If the HTTP client cannot be set up.
    pub fn restore(session: Session) -> Result<Self> {
        Self::builder().restore(session)
    }

    /// Checks the session with Apple, and renews it if it has expired. Other calls do this automatically.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::SignedOut`] if a person has to sign in again. A transient error says nothing about the session.
    pub async fn refresh(&self) -> Result<()> {
        let mut attempts = self.client.attempts();
        loop {
            let generation = self.client.state().generation;
            match self.client.renew(generation).await {
                Err(e) if e.is_transient() => attempts.pause(e).await?,
                result => return result.map(drop),
            }
        }
    }

    /// The current session. Store it whenever it has changed.
    pub fn session(&self) -> Session {
        self.client.session.get()
    }

    /// The Apple Account that is signed in.
    pub fn apple_account(&self) -> &str {
        &self.client.apple_account
    }

    /// Asks whether iCloud on the web is turned on for this account. This library depends on it.
    pub async fn web_access(&self) -> Result<WebAccess> {
        let operation = "check the web access";
        // The field `pcsRequired` of a service does not tell: it is also set without Advanced Data Protection.
        let body = Some(&Value::Null);
        let value = self.client.read(operation, Service::Setup, "requestWebAccessState", body).await?;
        match (value["isWebAccessAllowed"].as_bool(), value["isICDRSDisabled"].as_bool()) {
            (Some(false), _) => Ok(WebAccess::Disabled),
            (_, Some(true)) => Ok(WebAccess::ApprovalRequired),
            (Some(true), _) => Ok(WebAccess::Allowed),
            _ => Err(Error::unexpected(operation, "the web access is missing")),
        }
    }

    /// The photos of this account. Sends no request.
    pub fn photos(&self) -> Photos {
        Photos::new(self.client.clone())
    }

    pub(crate) fn signed_in(transport: Arc<Transport>, session: Session, account: Account) -> Self {
        Self::new(transport, session.of_account(&account.id), Some(Arc::new(account)))
    }

    fn new(transport: Arc<Transport>, session: Session, account: Option<Arc<Account>>) -> Self {
        let client = Client {
            transport,
            apple_account: session.apple_account().to_owned(),
            session: SharedSession::new(session),
            state: Mutex::new(State { generation: 0, account: account.map(Ok) }),
            refreshing: tokio::sync::Mutex::default(),
            changes: tokio::sync::Mutex::default(),
        };
        Self { client: Arc::new(client) }
    }
}

impl fmt::Debug for ICloud {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ICloud").finish_non_exhaustive()
    }
}

/// Settings for an [`ICloud`], from [`ICloud::builder`].
///
/// ```no_run
/// # async fn example(earlier: &pileus::Session) -> pileus::Result<()> {
/// use std::time::Duration;
/// use pileus::ICloud;
///
/// let sign_in = ICloud::builder()
///     .trusted_by(earlier)
///     .timeout(Duration::from_secs(20))
///     .sign_in("someone@example.com", "password")
///     .await?;
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug)]
#[must_use]
pub struct ICloudBuilder {
    trusted_by: Option<Session>,
    timeout: Duration,
    retry: RetryPolicy,
    endpoints: Endpoints,
}

impl Default for ICloudBuilder {
    fn default() -> Self {
        Self { trusted_by: None, timeout: TIMEOUT, retry: RetryPolicy::default(), endpoints: Endpoints::default() }
    }
}

impl ICloudBuilder {
    /// Uses the trust of an earlier session of the same account, so that Apple asks for no second factor. Ignored if
    /// the session is of another account.
    pub fn trusted_by(mut self, session: &Session) -> Self {
        self.trusted_by = Some(session.clone());
        self
    }

    /// How long to wait for a response, or for progress in a transfer. The default is 60 seconds. The total length of a
    /// transfer is not limited.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// How often to retry, and how long to wait in between.
    pub fn retry_policy(mut self, policy: RetryPolicy) -> Self {
        self.retry = policy;
        self
    }

    /// Other servers than Apple's default ones.
    pub fn endpoints(mut self, endpoints: Endpoints) -> Self {
        self.endpoints = endpoints;
        self
    }

    /// Like [`ICloud::restore`], with these settings.
    ///
    /// # Errors
    ///
    /// If the HTTP client cannot be set up.
    pub fn restore(self, session: Session) -> Result<ICloud> {
        let transport = Transport::new(self.endpoints, session.apple_account(), self.timeout, self.retry)?;
        Ok(ICloud::new(Arc::new(transport), session, None))
    }

    /// Like [`ICloud::sign_in`], with these settings.
    ///
    /// # Errors
    ///
    /// Those of [`ICloud::sign_in`].
    pub async fn sign_in(self, apple_account: &str, password: &str) -> Result<SignIn> {
        let account = apple_account.trim();
        if account.is_empty() || password.is_empty() {
            return Err(Error::invalid("sign in", "the account or the password is empty"));
        }
        let transport = Transport::new(self.endpoints, account, self.timeout, self.retry)?;
        // The trust token of another account is of no use.
        let session = match self.trusted_by.filter(|s| s.apple_account().eq_ignore_ascii_case(account)) {
            Some(session) => session.renamed(account),
            None => Session::new(account),
        };
        auth::sign_in(Arc::new(transport), session, password).await
    }
}

/// The services that requests go to.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Service {
    /// CloudKit, which has the records.
    Database,
    PhotosUpload,
    SharedLibrary,
    /// The account service. Its URL is part of the endpoints.
    Setup,
}

/// State shared by all handles of one [`ICloud`].
pub(crate) struct Client {
    transport: Arc<Transport>,
    apple_account: String,
    session: SharedSession,
    state: Mutex<State>,
    /// Held while the session is renewed.
    refreshing: tokio::sync::Mutex<()>,
    /// Held while records change, since Apple refuses one of two simultaneous changes.
    pub changes: tokio::sync::Mutex<()>,
}

struct State {
    /// Incremented with every attempt to renew the session. A request that is refused as signed out only triggers a
    /// renewal if there was none since it was sent.
    generation: u64,
    /// The result of the last renewal. `None` until the first call.
    account: Option<Result<Arc<Account>>>,
}

/// What a request needs from the session.
struct SignedIn {
    generation: u64,
    account: Arc<Account>,
}

impl Client {
    pub(crate) fn timeout(&self) -> Duration {
        self.transport.timeout
    }

    /// Counts the tries of one call.
    pub(crate) fn attempts(&self) -> Attempts {
        self.transport.retry.attempts()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Apple's id of this account.
    pub(crate) async fn account_id(&self) -> Result<String> {
        Ok(self.signed_in().await?.account.id.clone())
    }

    async fn signed_in(&self) -> Result<SignedIn> {
        let generation = {
            let state = self.state();
            match &state.account {
                Some(Ok(account)) => {
                    return Ok(SignedIn { generation: state.generation, account: account.clone() });
                }
                // Each renewal is an attempt to sign in. Repeating it in a loop could lock the account.
                Some(Err(error)) if error.kind() == ErrorKind::SignedOut => return Err(error.clone()),
                _ => state.generation,
            }
        };
        self.renew(generation).await
    }

    /// Renews the session, unless that happened since the caller saw `generation`. Calls that wait for the same renewal
    /// all get its result.
    async fn renew(&self, generation: u64) -> Result<SignedIn> {
        let _guard = self.refreshing.lock().await;
        {
            let state = self.state();
            if let Some(outcome) = state.account.as_ref().filter(|_| state.generation != generation) {
                let account = outcome.clone()?;
                return Ok(SignedIn { generation: state.generation, account });
            }
        }
        // Works on a copy, so that a session of another account is never stored as this one.
        let session = SharedSession::new(self.session.get());
        let outcome = self.refresh_session(&session).await;
        let mut state = self.state();
        state.generation += 1;
        let account = outcome.and_then(|account| {
            *self.session.lock() = session.get().belonging_to(&account.id)?;
            Ok(Arc::new(account))
        });
        state.account = Some(account.clone());
        Ok(SignedIn { generation: state.generation, account: account? })
    }

    /// Records that Apple refuses a session it has just renewed. Otherwise every later call would renew it again.
    fn give_up(&self, generation: u64, error: &Error) {
        let mut state = self.state();
        if state.generation == generation {
            state.generation += 1;
            state.account = Some(Err(error.clone()));
        }
    }

    /// Checks the session first, since creating a new one counts as a sign-in, about which Apple sends an email.
    async fn refresh_session(&self, session: &SharedSession) -> Result<Account> {
        let (has_cookies, has_token) = {
            let session = session.lock();
            (!session.cookies().is_empty(), session.token().is_some())
        };
        if has_cookies {
            match auth::validate(&self.transport, REFRESH, session).await {
                Ok(Login::Complete(account)) => return Ok(account),
                Ok(Login::SecondFactorRequired) => {}
                Err(e) if is_rejection(&e) => {}
                // A problem at Apple is no reason to sign in again.
                Err(e) => return Err(e),
            }
        }
        if !has_token {
            return Err(Error::new(ErrorKind::SignedOut, REFRESH));
        }
        match auth::log_in(&self.transport, REFRESH, session).await {
            Ok(Login::Complete(account)) => Ok(account),
            Ok(Login::SecondFactorRequired) => Err(Error::new(ErrorKind::SignedOut, REFRESH)),
            Err(e) if is_rejection(&e) => Err(e.with_kind(ErrorKind::SignedOut)),
            Err(e) => Err(e),
        }
    }

    /// Runs a read, and retries it after every transient error.
    pub(crate) async fn read(
        &self,
        operation: &'static str,
        service: Service,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value> {
        let mut attempts = self.attempts();
        loop {
            match self.call(operation, service, path, body).await {
                Err(e) if e.is_transient() => attempts.pause(e).await?,
                result => return result,
            }
        }
    }

    /// Sends one request, and again if the session had to be renewed. Without a body it is a `GET`. The error tells
    /// whether the request [was not sent](Error::is_worth_sending).
    pub(crate) async fn call(
        &self,
        operation: &'static str,
        service: Service,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value> {
        let unsent = |error: Error| error.with_operation(operation).before_sending();
        let signed_in = self.signed_in().await.map_err(unsent)?;
        match self.call_once(&signed_in, operation, service, path, body).await {
            Err(e) if e.kind() == ErrorKind::SignedOut => {}
            result => return result,
        }
        // The refused request had no effect, so it can be repeated.
        let signed_in = self.renew(signed_in.generation).await.map_err(unsent)?;
        let result = self.call_once(&signed_in, operation, service, path, body).await;
        if let Err(error) = &result
            && error.kind() == ErrorKind::SignedOut
        {
            self.give_up(signed_in.generation, error);
        }
        result
    }

    async fn call_once(
        &self,
        signed_in: &SignedIn,
        operation: &'static str,
        service: Service,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value> {
        let url = self.url(&signed_in.account, operation, service, path)?;
        let method = if body.is_some() { Method::POST } else { Method::GET };
        let content_type = match service {
            Service::Setup => "text/plain",
            _ => "text/plain;charset=UTF-8",
        };
        let mut request = self.transport.page_request(method, &url, content_type);
        if let Some(body) = body {
            request = request.body(body.to_string());
        }
        let cookies = self.session.lock().cookies().clone();
        let answer = self.transport.send(operation, request, &cookies).await?;
        // Tokens are only accepted from the account servers.
        self.keep(signed_in.generation, |session| match service {
            Service::Setup => session.update(&answer),
            _ => session.store_cookies(&answer),
        });
        let value = answer.into_json(operation)?;
        // A successful answer can contain refusals. Their `retryAfter` applies to all later requests, whatever happens
        // to this call.
        each_refusal(&value, &mut |refusal| self.transport.note(&Error::from_refusal(operation, refusal)));
        if value["serverErrorCode"].is_string() {
            return Err(Error::from_refusal(operation, &value));
        }
        Ok(value)
    }

    /// Updates the session from an answer, unless the session was renewed since the request was sent. The answer to an
    /// old session must not replace the cookies of the new one.
    fn keep(&self, generation: u64, take_over: impl FnOnce(&mut Session)) {
        let state = self.state();
        if state.generation == generation {
            take_over(&mut self.session.lock());
        }
    }

    fn url(&self, account: &Account, operation: &'static str, service: Service, path: &str) -> Result<String> {
        let address = |name: &str| account.service(operation, name);
        let mut url = match service {
            Service::Setup => return Ok(format!("{}/{path}", self.transport.endpoints.setup())),
            Service::Database => format!("{}/{path}", address("ckdatabasews")?),
            Service::PhotosUpload => format!("{}/photosupload/{path}", address("photosupload")?),
            Service::SharedLibrary => format!("{}/sharedlibrary/{path}", address("sharedlibrary")?),
        };
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        if let Service::Database = service {
            let client_id = self.session.lock().client_id().to_owned();
            query
                .append_pair("remapEnums", "true")
                .append_pair("getCurrentSyncToken", "true")
                .append_pair("dsid", &account.id)
                .append_pair("clientBuildNumber", BUILD)
                .append_pair("clientMasteringNumber", BUILD)
                .append_pair("clientId", &client_id);
        } else {
            query.append_pair("dsid", &account.id);
        }
        url.push('?');
        url.push_str(&query.finish());
        Ok(url)
    }

    /// Uploads the content of a file to a URL from Apple.
    pub(crate) async fn send_file(
        &self,
        operation: &'static str,
        url: &str,
        size: u64,
        body: reqwest::Body,
        activity: &Activity,
    ) -> Result<Value> {
        let request =
            self.transport.page_request(Method::POST, url, "text/plain").header(CONTENT_LENGTH, size).body(body);
        let generation = self.state().generation;
        let cookies = self.session.lock().cookies().clone();
        let answer = self.transport.send_file(operation, request, &cookies, activity).await?;
        // Tokens are only accepted from the account servers, not from content servers.
        self.keep(generation, |session| session.store_cookies(&answer));
        answer.into_json(operation).map_err(of_content_server)
    }

    /// Starts the download of a file from a URL from Apple.
    pub(crate) async fn fetch_file(&self, operation: &'static str, url: &str) -> Result<reqwest::Response> {
        let mut attempts = self.attempts();
        loop {
            match self.transport.download(operation, url).await {
                Err(e) if e.is_transient() => attempts.pause(e).await?,
                result => return result,
            }
        }
    }
}

/// Visits all refusals in an answer. Each service puts them somewhere else.
fn each_refusal(value: &Value, note: &mut impl FnMut(&Value)) {
    match value {
        Value::Array(parts) => parts.iter().for_each(|part| each_refusal(part, note)),
        Value::Object(parts) => {
            if error_code(value).is_some() || value["status"].as_u64().is_some_and(|status| status >= 400) {
                note(value);
            }
            parts.values().for_each(|part| each_refusal(part, note));
        }
        _ => {}
    }
}

/// Whether Apple rejected the session, as opposed to being unable to answer.
fn is_rejection(error: &Error) -> bool {
    matches!(error.kind(), ErrorKind::SignedOut | ErrorKind::Refused)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// It could replace the cookies of the new session.
    #[test]
    fn the_answer_to_an_old_session_is_not_kept() {
        let session = Session::from_json(r#"{"version": 1, "account": "someone@example.com"}"#).unwrap();
        let client = ICloud::restore(session).unwrap().client;
        client.give_up(0, &Error::new(ErrorKind::SignedOut, "test"));
        let mut kept = Vec::new();
        for generation in [0, 1] {
            client.keep(generation, |_| kept.push(generation));
        }
        assert_eq!(kept, [1]);
    }
}
