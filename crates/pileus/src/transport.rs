//! Sends requests: headers, cookies, timeouts and file content.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures_util::future::{Either, select};
use jiff::Timestamp;
use jiff::tz::Offset;
use reqwest::header::{CONTENT_TYPE, COOKIE, HeaderMap, ORIGIN, REFERER, RETRY_AFTER};
use reqwest::{Method, RequestBuilder, redirect};
use serde_json::Value;
use tokio::time::Instant;
use url::{Host, Url};

use crate::auth::cookies::{CookieJar, is_below};
use crate::error::{Cause, Error, ErrorKind, Result};
use crate::retry::{Restraint, RetryPolicy};

/// The user agent of a browser that icloud.com supports.
const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) \
                          Version/19.0 Safari/605.1.15";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// The maximum size of an answer. Two hundred records take about 2 MB.
const MAX_ANSWER: usize = 16 * 1024 * 1024;
/// The domains of iCloud, according to <https://support.apple.com/en-us/101555>. Requests only go there, even if an
/// answer contains another URL.
const APPLE: [&str; 5] = ["apple.com", "icloud.com", "icloud-content.com", "apple-cloudkit.com", "cdn-apple.com"];
const APPLE_IN_CHINA: [&str; 3] = ["apple.com.cn", "icloud.com.cn", "apzones.com"];

/// The servers to use. The default is Apple.
///
/// Other servers are useful for tests. Requests only go to these servers and to Apple. If all of them are on the
/// loopback interface, nothing is sent to Apple.
///
/// Each URL must use `https`, or `http` on the loopback interface.
///
/// ```
/// use pileus::Endpoints;
///
/// let local = Endpoints::default()
///     .with_auth("http://127.0.0.1:8000/auth")?
///     .with_setup("http://127.0.0.1:8000/setup")?
///     .with_home("http://[::1]:8000")?;
/// assert!(Endpoints::default().with_auth("http://example.com").is_err());
/// # Ok::<(), pileus::Error>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoints {
    auth: String,
    setup: String,
    home: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            auth: "https://idmsa.apple.com/appleauth/auth".into(),
            setup: "https://setup.icloud.com/setup/ws/1".into(),
            home: "https://www.icloud.com".into(),
        }
    }
}

impl Endpoints {
    /// Replaces the sign-in server, `https://idmsa.apple.com/appleauth/auth`.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::InvalidInput`] if it is not a URL, or uses neither `https` nor the loopback interface.
    pub fn with_auth(mut self, url: &str) -> Result<Self> {
        self.auth = checked(url)?;
        Ok(self)
    }

    /// Replaces the account server, `https://setup.icloud.com/setup/ws/1`.
    ///
    /// # Errors
    ///
    /// The same as [`with_auth`](Self::with_auth).
    pub fn with_setup(mut self, url: &str) -> Result<Self> {
        self.setup = checked(url)?;
        Ok(self)
    }

    /// Replaces the website that requests claim to come from, `https://www.icloud.com`.
    ///
    /// # Errors
    ///
    /// The same as [`with_auth`](Self::with_auth).
    pub fn with_home(mut self, url: &str) -> Result<Self> {
        self.home = checked(url)?;
        Ok(self)
    }

    pub(crate) fn auth(&self) -> &str {
        &self.auth
    }

    pub(crate) fn setup(&self) -> &str {
        &self.setup
    }

    pub(crate) fn home(&self) -> &str {
        &self.home
    }

    /// The origin of the sign-in page.
    pub(crate) fn auth_origin(&self) -> String {
        Url::parse(&self.auth).map(|url| url.origin().ascii_serialization()).unwrap_or_default()
    }

    /// The hosts that requests may go to.
    fn reach(&self) -> Reach {
        let own: Vec<_> = [&self.auth, &self.setup, &self.home].iter().filter_map(|url| Url::parse(url).ok()).collect();
        if own.iter().all(is_loopback) {
            return Reach::ThisMachine;
        }
        let mut domains: Vec<_> = APPLE.map(str::to_owned).into();
        if *self != Self::default() {
            domains.extend(APPLE_IN_CHINA.map(str::to_owned));
            domains.extend(own.iter().filter_map(Url::host_str).map(str::to_owned));
        }
        Reach::Below(domains)
    }
}

fn checked(url: &str) -> Result<String> {
    let invalid = |why| Error::invalid("set the endpoints", why);
    let parsed = Url::parse(url).map_err(|_| invalid("this is not a URL"))?;
    if parsed.scheme() == "https" || parsed.scheme() == "http" && is_loopback(&parsed) {
        Ok(url.trim_end_matches('/').to_owned())
    } else {
        Err(invalid("a URL must use https, or http on the loopback interface"))
    }
}

/// The hosts that requests may go to. Applies to URLs from Apple's answers and from the caller.
#[derive(Debug)]
enum Reach {
    /// Only the loopback interface, with or without encryption.
    ThisMachine,
    /// These hosts and their subdomains.
    Below(Vec<String>),
}

impl Reach {
    fn allows(&self, url: &Url) -> bool {
        match self {
            Self::ThisMachine => matches!(url.scheme(), "http" | "https") && is_loopback(url),
            Self::Below(domains) => {
                let host = url.host_str().unwrap_or_default();
                url.scheme() == "https" && domains.iter().any(|domain| host == domain || is_below(host, domain))
            }
        }
    }
}

fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(name)) => name == "localhost",
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// Sends requests. All requests go through here, so this is where rate limits are recorded and respected.
#[derive(Debug)]
pub(crate) struct Transport {
    http: reqwest::Client,
    pub endpoints: Endpoints,
    reach: Reach,
    pub timeout: Duration,
    pub retry: RetryPolicy,
    /// Shared by everything in this process that uses the same account.
    pub restraint: Arc<Restraint>,
}

/// A complete answer.
#[derive(Debug)]
pub(crate) struct Answer {
    pub url: Url,
    pub status: u16,
    pub headers: HeaderMap,
    pub body: String,
}

impl Answer {
    pub(crate) fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// `Null` if the body is not JSON.
    pub(crate) fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }

    pub(crate) fn refusal(&self, operation: &'static str) -> Error {
        Error::from_status(operation, self.status, &self.body).with_retry_after(retry_after(&self.headers))
    }

    /// The JSON of the body, or the error if Apple refused.
    pub(crate) fn into_json(self, operation: &'static str) -> Result<Value> {
        if !self.is_success() {
            return Err(self.refusal(operation));
        }
        serde_json::from_str(&self.body).map_err(|_| Error::unexpected(operation, "it is not JSON"))
    }
}

impl Transport {
    pub(crate) fn new(endpoints: Endpoints, account: &str, timeout: Duration, retry: RetryPolicy) -> Result<Self> {
        let mut http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(CONNECT_TIMEOUT.min(timeout))
            .redirect(redirect::Policy::none());
        let reach = endpoints.reach();
        if let Reach::ThisMachine = reach {
            // Unencrypted requests must stay on this machine, even if the environment sets a proxy.
            http = http.no_proxy();
        }
        let http = http
            .build()
            .map_err(|e| Error::new(ErrorKind::Io, "set up the HTTP client").with_source(cause(e, None)))?;
        let restraint = Restraint::of(endpoints.auth(), account);
        Ok(Self { http, endpoints, reach, timeout, retry, restraint })
    }

    /// Records the `Retry-After` of an error.
    pub(crate) fn note(&self, error: &Error) {
        if let Some(wait) = error.retry_after() {
            self.restraint.quiet.note(wait);
        }
    }

    /// Like `note`, for the content servers. Only "busy" applies to all requests; a missing file does not.
    fn note_content_server(&self, error: &Error) {
        if error.kind() == ErrorKind::Busy {
            self.note(error);
        }
    }

    pub(crate) fn request(&self, method: Method, url: &str) -> RequestBuilder {
        self.http.request(method, url)
    }

    /// Creates a request with the headers of icloud.com.
    pub(crate) fn page_request(&self, method: Method, url: &str, content_type: &'static str) -> RequestBuilder {
        let home = self.endpoints.home();
        self.request(method, url)
            .header(ORIGIN, home)
            .header(REFERER, format!("{home}/"))
            .header(CONTENT_TYPE, content_type)
    }

    /// Sends a request with its cookies, and waits for the complete answer.
    pub(crate) async fn send(
        &self,
        operation: &'static str,
        request: RequestBuilder,
        cookies: &CookieJar,
    ) -> Result<Answer> {
        self.restraint.quiet.wait(operation, self.retry).await?;
        let answer = tokio::time::timeout(self.timeout, self.exchange(operation, request, cookies)).await;
        let answer = answer.map_err(|_| Error::new(ErrorKind::Timeout, operation))??;
        if !answer.is_success() {
            self.note(&answer.refusal(operation));
        }
        Ok(answer)
    }

    /// Sends a request with a file as its body. The timeout applies to progress, not to the whole transfer. The body
    /// reports its progress to `activity`.
    pub(crate) async fn send_file(
        &self,
        operation: &'static str,
        request: RequestBuilder,
        cookies: &CookieJar,
        activity: &Activity,
    ) -> Result<Answer> {
        self.restraint.quiet.wait(operation, self.retry).await?;
        // Waiting for a `Retry-After` does not count as a stalled transfer.
        activity.touch();
        let exchange = std::pin::pin!(self.exchange(operation, request, cookies));
        let idle = std::pin::pin!(activity.idle_for(self.timeout));
        let answer = match select(exchange, idle).await {
            Either::Left((answer, _)) => answer?,
            Either::Right(_) => return Err(Error::new(ErrorKind::Timeout, operation)),
        };
        if !answer.is_success() {
            self.note_content_server(&answer.refusal(operation));
        }
        Ok(answer)
    }

    async fn exchange(&self, operation: &'static str, request: RequestBuilder, cookies: &CookieJar) -> Result<Answer> {
        let mut request = self.build(operation, request)?;
        let url = request.url().clone();
        if let Some(value) = cookies.header(&url, Timestamp::now()).and_then(|value| value.parse().ok()) {
            request.headers_mut().insert(COOKIE, value);
        }
        let start = Instant::now();
        let mut answer = self.http.execute(request).await.map_err(|e| connection_error(operation, e, &url))?;
        let (status, headers) = (answer.status().as_u16(), answer.headers().clone());
        let mut body = Vec::new();
        while let Some(piece) = answer.chunk().await.map_err(|e| connection_error(operation, e, &url))? {
            if body.len() + piece.len() > MAX_ANSWER {
                return Err(Error::unexpected(operation, "it is too large"));
            }
            body.extend_from_slice(&piece);
        }
        let body = String::from_utf8_lossy(&body).into_owned();
        log(operation, status, start);
        Ok(Answer { url, status, headers, body })
    }

    /// Starts a download, and returns once the answer begins. The URL is enough to authorize it, so no cookies are
    /// sent.
    pub(crate) async fn download(&self, operation: &'static str, url: &str) -> Result<reqwest::Response> {
        let request = self.build(operation, self.request(Method::GET, url))?;
        self.restraint.quiet.wait(operation, self.retry).await?;
        let url = request.url().clone();
        let start = Instant::now();
        let answer = match tokio::time::timeout(self.timeout, self.http.execute(request)).await {
            Ok(result) => result.map_err(|e| connection_error(operation, e, &url))?,
            Err(_) => return Err(Error::new(ErrorKind::Timeout, operation)),
        };
        let status = answer.status();
        log(operation, status.as_u16(), start);
        if status.is_success() {
            return Ok(answer);
        }
        let error = Error::from_status(operation, status.as_u16(), "").with_retry_after(retry_after(answer.headers()));
        self.note_content_server(&error);
        Err(of_content_server(error))
    }

    fn build(&self, operation: &'static str, request: RequestBuilder) -> Result<reqwest::Request> {
        let request = request.build().map_err(|_| Error::unexpected(operation, "it contains an invalid URL"))?;
        if !self.reach.allows(request.url()) {
            return Err(Error::unexpected(operation, "it contains a URL that is not Apple's"));
        }
        Ok(request)
    }
}

/// Refusals of the content servers say nothing about the session, which is never sent to them.
pub(crate) fn of_content_server(error: Error) -> Error {
    if error.kind() == ErrorKind::SignedOut { error.with_kind(ErrorKind::Refused) } else { error }
}

/// Logs a request, without its URL: that can authorize a download or identify a person.
fn log(operation: &'static str, status: u16, start: Instant) {
    let milliseconds = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    tracing::debug!(operation, status, milliseconds, "answered");
}

pub(crate) fn connection_error(operation: &'static str, error: reqwest::Error, url: &Url) -> Error {
    let kind = if error.is_timeout() { ErrorKind::Timeout } else { ErrorKind::Network };
    Error::new(kind, operation).with_source(cause(error, url.host_str()))
}

/// The text of an error and its sources, without the URL and the host.
pub(crate) fn cause(error: reqwest::Error, host: Option<&str>) -> Cause {
    let error = error.without_url();
    let mut text = error.to_string();
    let mut source = std::error::Error::source(&error);
    while let Some(error) = source {
        text = format!("{text}: {error}");
        source = error.source();
    }
    Cause(without_host(text, host))
}

/// Removes the host, which can tell where the photos of an account are stored.
fn without_host(text: String, host: Option<&str>) -> String {
    match host {
        Some(host) if !host.is_empty() => text.replace(host, "the host"),
        _ => text,
    }
}

/// When a transfer last made progress.
#[derive(Clone, Debug)]
pub(crate) struct Activity(Arc<Mutex<Instant>>);

impl Activity {
    pub(crate) fn start() -> Self {
        Self(Arc::new(Mutex::new(Instant::now())))
    }

    pub(crate) fn touch(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
    }

    /// Completes once there was no progress for this long.
    async fn idle_for(&self, limit: Duration) {
        loop {
            let last = *self.0.lock().unwrap_or_else(PoisonError::into_inner);
            match limit.checked_sub(last.elapsed()) {
                None | Some(Duration::ZERO) => return,
                Some(rest) => tokio::time::sleep(rest).await,
            }
        }
    }
}

/// Reads `Retry-After`, in seconds or as a date, and `CKRetryAfter`.
fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let read = |name: &str| {
        let value = headers.get(name)?.to_str().ok()?.trim();
        if let Some(wait) = value.parse().ok().and_then(|seconds| Duration::try_from_secs_f64(seconds).ok()) {
            return Some(wait);
        }
        let wait = http_date(value)?.duration_since(Timestamp::now());
        Some(Duration::try_from(wait).unwrap_or(Duration::ZERO))
    };
    read(RETRY_AFTER.as_str()).max(read("CKRetryAfter"))
}

/// Parses an HTTP date, such as `Wed, 21 Oct 2099 07:28:00 GMT`, or that of an old cookie, such as `Wednesday,
/// 21-Oct-99 07:28:00 GMT`.
pub(crate) fn http_date(value: &str) -> Option<Timestamp> {
    const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let value = value.split_once(',').map_or(value, |(_, rest)| rest);
    let mut parts = value.split([' ', '-', ':']).filter(|part| !part.is_empty());
    let day = parts.next()?.parse().ok()?;
    let month = parts.next()?.to_ascii_lowercase();
    let month = MONTHS.iter().position(|name| month.starts_with(name))? + 1;
    // RFC 6265: two-digit years are between 1970 and 2069.
    let year = match parts.next()?.parse().ok()? {
        year @ 0..70 => 2000 + year,
        year @ 70..100 => 1900 + year,
        year => year,
    };
    let mut time = || parts.next()?.parse::<i8>().ok();
    let (hour, minute, second) = (time()?, time()?, time()?);
    let date = jiff::civil::DateTime::new(year, i8::try_from(month).ok()?, day, hour, minute, second, 0).ok()?;
    Offset::UTC.to_timestamp(date).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn endpoints(auth: &str) -> Result<Endpoints> {
        Endpoints::default()
            .with_auth(auth)?
            .with_setup("https://setup.example.com")?
            .with_home("https://www.example.com/")
    }

    #[test]
    fn addresses_have_to_be_encrypted() {
        for address in ["https://a.example.com/auth", "http://127.0.0.1:1/auth", "http://localhost", "http://[::1]:9"] {
            assert!(endpoints(address).is_ok(), "{address}");
        }
        for address in ["http://a.example.com", "ftp://127.0.0.1", "http://127.0.0.1.example.com", "", "example.com"] {
            assert_eq!(endpoints(address).unwrap_err().kind(), ErrorKind::InvalidInput, "{address}");
        }
        assert_eq!(endpoints("https://a.example.com/").unwrap().home(), "https://www.example.com");
        assert_eq!(Endpoints::default().auth_origin(), "https://idmsa.apple.com");
    }

    /// Otherwise a `Retry-After` longer than the timeout would end every running upload.
    #[tokio::test]
    async fn a_pause_is_no_time_in_which_nothing_moved() {
        let (pause, timeout) = (Duration::from_millis(900), Duration::from_millis(600));
        let retry = RetryPolicy::none().max_delay(Duration::from_secs(5));
        // Hangs up at once. If nothing listens on a port, Windows takes two seconds to say so.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let there = &format!("http://{}/", listener.local_addr().unwrap());
        std::thread::spawn(move || listener.accept().map(drop));
        let endpoints = Endpoints::default().with_auth(there).unwrap().with_setup(there).unwrap();
        let endpoints = endpoints.with_home(there).unwrap();
        let transport = Transport::new(endpoints, "someone@example.com", timeout, retry).unwrap();
        transport.restraint.quiet.note(pause);
        let activity = Activity::start();
        let request = transport.page_request(Method::POST, there, "text/plain");
        let error = transport.send_file("test", request, &CookieJar::default(), &activity).await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Network, "{error}");
        assert!(activity.0.lock().unwrap().elapsed() < pause);
    }

    #[test]
    fn addresses_from_apple_have_to_be_its_own() {
        let allows = |endpoints: &Endpoints, url: &str| endpoints.reach().allows(&url.parse().unwrap());
        let apple = Endpoints::default();
        assert!(allows(&apple, "https://p1.icloud.com/x"));
        assert!(allows(&apple, "https://CVWS.icloud-content.com:443/x"));
        assert!(!allows(&apple, "http://p1.icloud.com/x"));
        assert!(!allows(&apple, "http://127.0.0.1/x"));
        // With another endpoint elsewhere, the loopback interface is not allowed.
        let elsewhere = endpoints("http://127.0.0.1:1").unwrap();
        assert!(!allows(&elsewhere, "http://127.0.0.1:1/x"));
        // The other custom endpoints, and their subdomains.
        assert!(allows(&elsewhere, "https://setup.example.com/x"));
        assert!(allows(&elsewhere, "https://p1.www.example.com/x"));
        assert!(allows(&elsewhere, "https://p1.icloud.com.cn/x"));
        for address in [
            "https://example.com/x",
            "https://icloud.com.example.com/x",
            "https://noticloud.com/x",
            "https://p1.icloud.com@example.com/x",
            "https://p1.icloud.com.cn/x",
            "https://127.0.0.1/x",
        ] {
            assert!(!allows(&apple, address), "{address}");
        }
        let here = "http://127.0.0.1:1";
        let local = Endpoints::default().with_auth(here).unwrap().with_setup(here).unwrap().with_home(here).unwrap();
        assert!(allows(&local, "http://127.0.0.1:2/x"));
        assert!(!allows(&local, "http://example.com/x"));
        assert!(!allows(&local, "https://p1.icloud.com/x"));
    }

    #[test]
    fn errors_do_not_name_the_host() {
        let text = "certificate not valid for name \"p1.icloud.com\"";
        let hidden = without_host(text.to_owned(), Some("p1.icloud.com"));
        assert_eq!(hidden, "certificate not valid for name \"the host\"");
        assert_eq!(
            (without_host(text.to_owned(), Some("")).as_str(), without_host(text.to_owned(), None).as_str()),
            (text, text)
        );
    }

    /// A two-digit year must not be read as the first century.
    #[test]
    fn dates() {
        let date = |value: &str| http_date(value).map(|t| t.to_string()).unwrap_or_default();
        assert_eq!(date("Wed, 21 Oct 2099 07:28:00 GMT"), "2099-10-21T07:28:00Z");
        assert_eq!(date("Wed, 21-Oct-2099 07:28:00 GMT"), "2099-10-21T07:28:00Z");
        assert_eq!(date("Wednesday, 21-Oct-37 07:28:00 GMT"), "2037-10-21T07:28:00Z");
        assert_eq!(date("Thursday, 01-Jan-70 00:00:00 GMT"), "1970-01-01T00:00:00Z");
        for nonsense in
            ["", "soon", "Wed, 41 Oct 2099 07:28:00 GMT", "21 Oct", "21 Oct 99999999999 1:1:1", "1 é 1 1:1:1"]
        {
            assert_eq!(date(nonsense), "", "{nonsense}");
        }
    }

    #[test]
    fn how_long_to_wait() {
        let of = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(RETRY_AFTER, value.parse().unwrap());
            retry_after(&headers)
        };
        assert_eq!(of("7"), Some(Duration::from_secs(7)));
        assert_eq!(of("Thu, 01 Jan 1970 00:00:00 GMT"), Some(Duration::ZERO));
        assert!(of("Wed, 21 Oct 2099 07:28:00 GMT").unwrap() > Duration::from_secs(86_400));
        assert_eq!(of("0.5"), Some(Duration::from_millis(500)));
        assert_eq!(of("later"), None);
        assert_eq!(of("-5"), None);
        let mut both = HeaderMap::new();
        both.insert(RETRY_AFTER, "7".parse().unwrap());
        both.insert("CKRetryAfter", "9".parse().unwrap());
        assert_eq!(retry_after(&both), Some(Duration::from_secs(9)));
        assert_eq!(retry_after(&HeaderMap::new()), None);
    }
}
